//! Request metrics for `/ops/metrics`: counts, errors, latency and bytes per
//! route, gathered by one layer on the API router ([`track`]). The sealed
//! envelope routes every opened request through that router again, so the
//! layer sees each request once, with the status the handler answered. Beside
//! them, how long WASM runs take ([`wasm_run`]) and how a call's time splits
//! between its run and its commit ([`call_phase`]).
//!
//! Labels are route templates (`/apps/{app}/intents`), route groups, status
//! classes, error codes, run kinds and call phases: never an id, a name, a
//! method or anything from a request's body. Whoever scrapes the metrics is the operator, who must learn no
//! more than counts.
//!
//! Where v1's merod exported the same measure, the name and labels are v1's
//! (`http_requests_total`, `http_request_duration_seconds`, `merod_build_info`,
//! `process_*`, `storage_disk_usage_bytes`), so dashboards built on them keep
//! working; what v1 had no equivalent for is `calimero_*`.
//!
//! The registry is process-wide: in a test that runs several nodes in one
//! process, each node's `/ops/metrics` shows the sum of all of them.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::HttpBody as _;
use axum::extract::{MatchedPath, Request};
use axum::middleware::Next;
use axum::response::Response;
use calimero_app_host::InvocationKind;

/// Upper bounds, in seconds, of the request duration histogram's buckets: 1 ms
/// doubling to about 16 s, v1's `exponential_buckets(0.001, 2.0, 15)`.
const DURATION_BUCKETS: [f64; 15] = [
    0.001, 0.002, 0.004, 0.008, 0.016, 0.032, 0.064, 0.128, 0.256, 0.512, 1.024, 2.048, 4.096,
    8.192, 16.384,
];

/// Upper bounds, in seconds, of the WASM run and call phase histograms'
/// buckets: 250 µs doubling to about 16 s. A small call runs in well under a
/// millisecond, a call's budget is 2 s and an action's 10 s.
const RUN_BUCKETS: [f64; 17] = [
    0.000_25, 0.000_5, 0.001, 0.002, 0.004, 0.008, 0.016, 0.032, 0.064, 0.128, 0.256, 0.512, 1.024,
    2.048, 4.096, 8.192, 16.384,
];

/// `(method, route template, status class)`: v1's `HttpLabels`.
type HttpKey = (String, String, &'static str);

/// The error code an [`crate::error::ApiError`] answered with, carried on its
/// response for [`track`].
#[derive(Clone, Debug)]
pub struct ErrorCode(pub String);

/// Cumulative counts over the `N` upper bounds it is observed and rendered with.
struct Histogram<const N: usize> {
    buckets: [u64; N],
    count: u64,
    sum: f64,
}

impl<const N: usize> Default for Histogram<N> {
    fn default() -> Self {
        Self {
            buckets: [0; N],
            count: 0,
            sum: 0.0,
        }
    }
}

impl<const N: usize> Histogram<N> {
    fn observe(&mut self, bounds: &[f64; N], secs: f64) {
        for (bucket, le) in self.buckets.iter_mut().zip(bounds) {
            if secs <= *le {
                *bucket += 1;
            }
        }
        self.count += 1;
        self.sum += secs;
    }

    /// `name`'s `_bucket`, `_sum` and `_count` samples under `labels`.
    fn render(&self, out: &mut String, name: &str, labels: &str, bounds: &[f64; N]) {
        for (le, n) in bounds.iter().zip(self.buckets) {
            let _w = writeln!(out, "{name}_bucket{{{labels},le=\"{le}\"}} {n}");
        }
        let _w = writeln!(
            out,
            "{name}_bucket{{{labels},le=\"+Inf\"}} {}\n{name}_sum{{{labels}}} {}\n{name}_count{{{labels}}} {}",
            self.count, self.sum, self.count
        );
    }
}

/// The `kind` label of a WASM run: what the invocation was, never which app or
/// method.
const fn run_kind(kind: InvocationKind) -> &'static str {
    match kind {
        InvocationKind::Call => "call",
        InvocationKind::View => "view",
        InvocationKind::Action => "action",
        InvocationKind::Timer => "timer",
        InvocationKind::XcallDeliver => "xcall",
        InvocationKind::Init => "init",
        InvocationKind::Migrate => "migrate",
    }
}

/// Bounds for [`run_phase`]: a run's parts take microseconds.
const PHASE_BUCKETS: [f64; 15] = [
    0.000_005, 0.000_01, 0.000_02, 0.000_04, 0.000_08, 0.000_16, 0.000_32, 0.000_64, 0.001_28,
    0.002_56, 0.005_12, 0.010_24, 0.020_48, 0.040_96, 0.081_92,
];

/// A part of one WASM run's time ([`run_phase`]): the node's two before a view's run, then the
/// engine's four (`calimero_app_engine_wasmtime::RunPhase`).
#[derive(Clone, Copy, Debug)]
pub enum RunPhase {
    /// A view's preparation before its run: the state view and the invocation.
    Prepare,
    /// A view's hand-off off the async workers (`node::off_workers`), until its run begins.
    Dispatch,
    /// The engine's store, host state, memory limiter, epoch deadline and fuel.
    Store,
    /// The component's instance, from its pre-linked form.
    Instantiate,
    /// The guest's export: its own work and its host calls.
    Call,
    /// The host core's finish (the diff, the events, the answer) and the store's drop.
    Finish,
}

impl RunPhase {
    const ALL: [Self; 6] = [
        Self::Prepare,
        Self::Dispatch,
        Self::Store,
        Self::Instantiate,
        Self::Call,
        Self::Finish,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Prepare => "prepare",
            Self::Dispatch => "dispatch",
            Self::Store => "store",
            Self::Instantiate => "instantiate",
            Self::Call => "call",
            Self::Finish => "finish",
        }
    }
}

impl From<calimero_app_engine_wasmtime::RunPhase> for RunPhase {
    fn from(p: calimero_app_engine_wasmtime::RunPhase) -> Self {
        use calimero_app_engine_wasmtime::RunPhase as Engine;
        match p {
            Engine::Store => Self::Store,
            Engine::Instantiate => Self::Instantiate,
            Engine::Call => Self::Call,
            Engine::Finish => Self::Finish,
        }
    }
}

/// The two parts of a logged call's time on the app's leader ([`call_phase`]).
#[derive(Clone, Copy, Debug)]
pub enum CallPhase {
    /// The WASM run that built the entry.
    Run,
    /// From the entry's proposal until the log committed it and this node
    /// applied it.
    Commit,
}

impl CallPhase {
    const ALL: [Self; 2] = [Self::Run, Self::Commit];

    const fn label(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Commit => "commit",
        }
    }
}

#[derive(Default)]
struct Registry {
    /// Requests answered.
    requests: BTreeMap<HttpKey, u64>,
    /// `(group, code)` → error answers.
    errors: BTreeMap<(&'static str, String), u64>,
    /// Time to the response's head.
    durations: BTreeMap<HttpKey, Histogram<{ DURATION_BUCKETS.len() }>>,
    /// [`run_kind`] → wall time of the WASM runs this node made.
    wasm_runs: BTreeMap<&'static str, Histogram<{ RUN_BUCKETS.len() }>>,
    /// A logged call's time by [`CallPhase`].
    call_phases: [Histogram<{ RUN_BUCKETS.len() }>; CallPhase::ALL.len()],
    /// A WASM run's time by [`RunPhase`].
    run_phases: [Histogram<{ PHASE_BUCKETS.len() }>; RunPhase::ALL.len()],
    /// Sealed envelope requests, by endpoint (`handshake`, `exchange`), from the envelope
    /// arriving to its sealed answer's head ([`sealed`]).
    sealed: BTreeMap<&'static str, Histogram<{ RUN_BUCKETS.len() }>>,
    /// group → requests being handled now.
    in_flight: BTreeMap<&'static str, i64>,
    /// group → request body bytes, as each body's length says (capped).
    request_bytes: BTreeMap<&'static str, u64>,
    /// group → response body bytes, where the length was known up front.
    response_bytes: BTreeMap<&'static str, u64>,
    /// Raft messages whose addressee did not check out, by [`RaftAddressee`].
    raft_misaddressed: BTreeMap<&'static str, u64>,
    /// Log entries this node could not decode (its group stopped on each), by [`LogKind`].
    undecodable: [u64; LogKind::ALL.len()],
    /// The root system group's state size here.
    system_state_bytes: u64,
    /// Each tenant and session group's state size here, by family (`tenant`, `session`) and group: rendered summed per family.
    family_state_bytes: BTreeMap<(&'static str, String), u64>,
    /// Client requests answered `503` at once because the node served as many
    /// as it takes (`api::admit`).
    requests_shed: u64,
    /// Route template → requests this node relayed whole to a node holding the organization
    /// they name (`api/relay.rs`), because it holds no copy.
    relayed: BTreeMap<String, u64>,
    /// Fresh reads of an organization this node holds no copy of, refused rather than judged
    /// on root's mirror (`Node::org_fresh`): a route that should relay and does not.
    fresh_without_copy: u64,
    /// Waits to catch up on a system-family group that failed, by family.
    catch_up_failures: BTreeMap<&'static str, u64>,
    job_scratch_refused: u64,
    /// Live views' runs and answers, by [`LiveView`].
    live_views: [u64; LiveView::ALL.len()],
    /// `(group, peer)` → the index at which this leader last found that
    /// replica's state digest different from its own ([`digest_compared`]).
    diverged: BTreeMap<(u64, u64), u64>,
    /// Times a comparison found a replica newly different.
    divergences: u64,
    /// Group → comparisons that could tell (agreed or differed), so a quiet
    /// `diverged` can be told from a comparison that never ran.
    compared: BTreeMap<u64, u64>,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Mutex::default);

/// When this process started, for `process_start_time_seconds`: from the
/// kernel on Linux, else when the node started serving.
static STARTED: LazyLock<f64> = LazyLock::new(|| {
    #[cfg(target_os = "linux")]
    if let Some(at) = linux_start_time() {
        return at;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
});

/// The process's start in Unix seconds: boot time (`btime` in `/proc/stat`)
/// plus its `starttime` ticks after boot (`/proc/self/stat`, field 22).
#[cfg(target_os = "linux")]
fn linux_start_time() -> Option<f64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let boot = std::fs::read_to_string("/proc/stat").ok()?;
    start_time(&stat, &boot)
}

#[cfg(target_os = "linux")]
fn start_time(stat: &str, boot: &str) -> Option<f64> {
    let (_, rest) = stat.rsplit_once(')')?;
    let ticks: u64 = rest.split_whitespace().nth(19)?.parse().ok()?;
    let btime: u64 = boot
        .lines()
        .find_map(|l| l.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()?;
    Some(btime as f64 + ticks as f64 / USER_HZ)
}

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why `internal/raft` counted a message ([`raft_misaddressed`]).
#[derive(Clone, Copy, Debug)]
pub enum RaftAddressee {
    /// Addressed to another node: refused (`421 NOT_ADDRESSEE`).
    NotAddressee,
    /// No addressee (a peer on a release before it): accepted with a warning
    /// for now, refused from the release after.
    NoTarget,
}

impl RaftAddressee {
    const ALL: [Self; 2] = [Self::NotAddressee, Self::NoTarget];

    const fn label(self) -> &'static str {
        match self {
            Self::NotAddressee => "not_addressee",
            Self::NoTarget => "no_target",
        }
    }
}

/// Count one Raft message whose addressee did not check out; returns the
/// count so far for `reason`.
pub fn raft_misaddressed(reason: RaftAddressee) -> u64 {
    let mut r = registry();
    let n = r.raft_misaddressed.entry(reason.label()).or_default();
    *n += 1;
    *n
}

/// Which log an entry [`undecodable_entry`] counted was in.
#[derive(Clone, Copy, Debug)]
pub enum LogKind {
    System,
    App,
}

impl LogKind {
    const ALL: [Self; 2] = [Self::System, Self::App];

    const fn label(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::App => "app",
        }
    }
}

/// Count one log entry this node could not decode, on which its group stopped
/// rather than skip it; returns the count so far for `log`.
pub fn undecodable_entry(log: LogKind) -> u64 {
    let mut r = registry();
    let n = &mut r.undecodable[log as usize];
    *n += 1;
    *n
}

/// Count one client request answered `503` at once because the node already
/// served as many as `Config::max_inflight_requests` allows (`api::admit`).
pub fn request_shed() {
    registry().requests_shed += 1;
}

/// Count one request relayed whole to a node holding the organization it names, by its route
/// template ([Clients are sent to a holder](https://calimero-network.github.io/core/protocol/write-path/#clients-are-sent-to-a-holder)).
pub fn relayed(route: &str) {
    *registry().relayed.entry(route.to_owned()).or_default() += 1;
}

/// The requests of `route` this node relayed so far (every node of a test process together).
pub fn relayed_of(route: &str) -> u64 {
    registry().relayed.get(route).copied().unwrap_or_default()
}

/// Count one fresh read of an organization this node holds no copy of (`Node::org_fresh`).
pub fn fresh_without_copy() {
    registry().fresh_without_copy += 1;
}

/// Count one wait to catch up on a group of `family` (`root`, `tenant`, `session`) that failed.
pub fn catch_up_failed(family: &'static str) {
    *registry().catch_up_failures.entry(family).or_default() += 1;
}

/// The failed waits on groups of `family` so far (every node of a test process together).
pub fn catch_up_failures_of(family: &str) -> u64 {
    let r = registry();
    r.catch_up_failures.get(family).copied().unwrap_or_default()
}

/// Count one job node this node sent no work to because its attestation does not keep its runs'
/// files from the host (no mero-kms disk record, and not in memory).
pub fn job_scratch_refused() {
    registry().job_scratch_refused += 1;
}

/// What happened to a watched view due a run ([`crate::watch::Runs`]).
#[derive(Clone, Copy, Debug)]
pub enum LiveView {
    /// The view ran.
    Rerun,
    /// Another watch's run of the same view, arguments and caller answered it.
    Shared,
    /// Its answer was the one the client holds: no frame.
    Unchanged,
    /// The node's per-second budget put the run off to a longer interval.
    Deferred,
}

impl LiveView {
    const ALL: [Self; 4] = [Self::Rerun, Self::Shared, Self::Unchanged, Self::Deferred];

    const fn label(self) -> &'static str {
        match self {
            Self::Rerun => "rerun",
            Self::Shared => "shared",
            Self::Unchanged => "unchanged",
            Self::Deferred => "deferred",
        }
    }
}

/// Count one [`LiveView`] outcome.
pub fn live_view(what: LiveView) {
    registry().live_views[what as usize] += 1;
}

/// Note a system-family group's state size: the bytes of its rows here (`Node::note_system_state_sizes`, as `/metrics` is read). `family` is `root`, `tenant` or
/// `session`, and `group` names the tenant's organization or the session shard (empty for
/// root). Root's goes to `calimero_system_state_bytes`, as before the control plane was
/// sharded; every family's to `calimero_system_family_state_bytes`, summed per family, so
/// the series stay a handful however many organizations there are.
pub fn system_state_bytes(family: &'static str, group: String, bytes: usize) {
    let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
    let mut r = registry();
    if family == "root" {
        r.system_state_bytes = bytes;
    }
    let _prev = r.family_state_bytes.insert((family, group), bytes);
}

/// The state size [`system_state_bytes`] last recorded for one group of `family` (`group`:
/// the organization for a tenant group, the shard for a session group, empty for root).
pub fn family_state_bytes_of(family: &'static str, group: &str) -> Option<u64> {
    registry()
        .family_state_bytes
        .get(&(family, group.to_owned()))
        .copied()
}

/// Forget a tenant group's state size: this node stopped hosting it (its organization was
/// deleted).
pub fn forget_family_state(family: &'static str, group: &str) {
    let _gone = registry()
        .family_state_bytes
        .remove(&(family, group.to_owned()));
}

/// Note how a group's state digest compared with a replica's
/// (`Node::compare_digests`); answers whether that changed what is recorded
/// for the pair (it differs now and did not, or agrees now and did not). A
/// comparison that could not tell leaves it as it was.
pub fn digest_compared(group: u64, peer: u64, outcome: calimero_log::Comparison) -> bool {
    let mut r = registry();
    if !matches!(outcome, calimero_log::Comparison::Unknown) {
        *r.compared.entry(group).or_default() += 1;
    }
    match outcome {
        calimero_log::Comparison::Differ { index, .. } => {
            let first = r.diverged.insert((group, peer), index).is_none();
            if first {
                r.divergences += 1;
            }
            first
        }
        calimero_log::Comparison::Agree { .. } => r.diverged.remove(&(group, peer)).is_some(),
        calimero_log::Comparison::Unknown => false,
    }
}

/// Note one WASM run's wall time on this node, whatever became of its result.
pub fn wasm_run(kind: InvocationKind, wall: Duration) {
    registry()
        .wasm_runs
        .entry(run_kind(kind))
        .or_default()
        .observe(&RUN_BUCKETS, wall.as_secs_f64());
}

/// Note one part of a logged call's time on the app's leader.
pub fn call_phase(phase: CallPhase, took: Duration) {
    registry().call_phases[phase as usize].observe(&RUN_BUCKETS, took.as_secs_f64());
}

/// Note how long one part of a WASM run took ([`RunPhase`]).
pub fn run_phase(phase: RunPhase, took: Duration) {
    registry().run_phases[phase as usize].observe(&PHASE_BUCKETS, took.as_secs_f64());
}

/// Read the process's start time; called once when the node starts serving.
pub fn mark_started() {
    let _ = *STARTED;
}

/// When this process started, whole Unix seconds.
pub(crate) fn started() -> u64 {
    *STARTED as u64
}

/// A route template's group: what a dashboard plots side by side.
#[must_use]
pub fn group(route: &str) -> &'static str {
    let in_app = |tail: &str| {
        route
            .strip_prefix("/apps/{app}")
            .is_some_and(|r| r.starts_with(tail))
    };
    match route {
        "/health" => "health",
        // What the cluster attests about its node releases: governance and deadlines.
        "/attestation" | "/releases" => "attestation",
        "/internal/raft" | "/internal/raft-batch" => "raft",
        "/apps/{app}/intents" => "calls",
        "/apps/{app}/views" => "views",
        _ if route.starts_with("/auth/passkey/")
            || route == "/auth/refresh"
            || route.starts_with("/sign-up") =>
        {
            "sign_in"
        }
        _ if route.starts_with("/auth") || route.starts_with("/joint-accounts") => "account",
        _ if in_app("/events") || in_app("/presence") => "streams",
        _ if route.starts_with("/apps") => "apps",
        _ if route.starts_with("/orgs") || route.starts_with("/invites") => "orgs",
        _ if route.starts_with("/bundles")
            || route.starts_with("/packages")
            || route.starts_with("/package-origins")
            || route.starts_with("/publishers")
            || route.starts_with("/deployers")
            || route.starts_with("/deployments") =>
        {
            "packages"
        }
        // A holder's recovery is admitted by the operator: an ops question.
        _ if route.starts_with("/ops") || route.starts_with("/recover/") => "ops",
        _ if route.starts_with("/consent") || route.starts_with("/account/") => "consent",
        _ if route.starts_with("/internal") => "internal",
        _ => "other",
    }
}

/// An error code fit to be a label: the node's own codes are upper-case
/// words; anything else is counted as `OTHER`.
fn code_label(code: &str) -> String {
    let fits = !code.is_empty()
        && code.len() <= 40
        && code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    if fits {
        code.to_owned()
    } else {
        "OTHER".to_owned()
    }
}

/// A status as v1 labelled it: its class (`2xx`, `4xx`, ...), not its code.
fn status_class(status: u16) -> &'static str {
    match status {
        100..=199 => "1xx",
        200..=299 => "2xx",
        300..=399 => "3xx",
        400..=499 => "4xx",
        500..=599 => "5xx",
        _ => "unknown",
    }
}

/// A body length fit to count: what the body says it holds, never more than
/// the sealed cap, which no request or answer of the node's passes. A caller's
/// `Content-Length` on an unsealed route is its own claim.
fn body_bytes(exact: Option<u64>) -> u64 {
    let cap = calimero_sealed::server::MAX_SEALED_BYTES as u64;
    exact.unwrap_or(0).min(cap)
}

/// One request in flight: counted as `cancelled` if its future is dropped
/// before the handler answers (a client gone, a stream reset, the sealed
/// connection closed), so the gauge never leaks and the request is counted.
struct InFlight {
    group: &'static str,
    key: Option<(String, String)>,
    started: Instant,
}

impl InFlight {
    fn start(group: &'static str, method: String, route: String) -> Self {
        *registry().in_flight.entry(group).or_default() += 1;
        Self {
            group,
            key: Some((method, route)),
            started: Instant::now(),
        }
    }

    /// The handler answered `response`.
    fn answered(mut self, response: &Response) {
        let Some((method, route)) = self.key.take() else {
            return;
        };
        let status = response.status().as_u16();
        // A refusal no `ApiError` built (an extractor's, the body limit's)
        // carries no code.
        let code = response
            .extensions()
            .get::<ErrorCode>()
            .map(|c| code_label(&c.0))
            .or_else(|| (status >= 400).then(|| "OTHER".to_owned()));
        let sent = body_bytes(response.body().size_hint().exact());
        let mut r = registry();
        r.finish((method, route, status_class(status)), self.started);
        if let Some(code) = code {
            let n = r.errors.entry((self.group, code)).or_default();
            *n = n.saturating_add(1);
        }
        let n = r.response_bytes.entry(self.group).or_default();
        *n = n.saturating_add(sent);
        // Release the registry before `self` drops, which takes it again.
        drop(r);
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        let mut r = registry();
        if let Some((method, route)) = self.key.take() {
            r.finish((method, route, "cancelled"), self.started);
        }
        *r.in_flight.entry(self.group).or_default() -= 1;
    }
}

impl Registry {
    fn finish(&mut self, key: HttpKey, started: Instant) {
        let n = self.requests.entry(key.clone()).or_default();
        *n = n.saturating_add(1);
        self.durations
            .entry(key)
            .or_default()
            .observe(&DURATION_BUCKETS, started.elapsed().as_secs_f64());
    }
}

/// The layer: count, time and size every request the router matched. It is a
/// `route_layer`, so a request no route matched (404, 405) is not counted, nor
/// is what is answered before the router: the sealed layer's own refusals and
/// handshakes, and app frontends (`app_host`).
pub async fn track(route: MatchedPath, request: Request, next: Next) -> Response {
    let route = route.as_str().to_owned();
    let group = group(&route);
    let declared = body_bytes(request.body().size_hint().exact());
    {
        let mut r = registry();
        let n = r.request_bytes.entry(group).or_default();
        *n = n.saturating_add(declared);
    }
    let flight = InFlight::start(group, request.method().as_str().to_owned(), route);
    let response = next.run(request).await;
    flight.answered(&response);
    response
}

/// The layer outside the sealed envelope (`calimero_sealed::intercept`): time each envelope
/// request, handshake or exchange, to its answer's head. An exchange's time less the
/// `http_request_duration_seconds` of the request it carried is what the envelope cost:
/// opening, sealing and the session's checks.
pub async fn sealed(
    axum::extract::State(transport): axum::extract::State<
        std::sync::Arc<calimero_sealed::SealedTransport>,
    >,
    request: Request,
    next: Next,
) -> Response {
    let Some(endpoint) = transport.envelope(request.uri().path()) else {
        return next.run(request).await;
    };
    let started = Instant::now();
    let response = next.run(request).await;
    registry()
        .sealed
        .entry(endpoint)
        .or_default()
        .observe(&RUN_BUCKETS, started.elapsed().as_secs_f64());
    response
}

/// A [`calimero_log::timings::Timing`] as a Prometheus histogram.
fn render_timing(out: &mut String, name: &str, help: &str, t: &calimero_log::timings::Timing) {
    let s = t.snapshot();
    let _w = writeln!(out, "# HELP {name} {help}\n# TYPE {name} histogram");
    for (le, n) in calimero_log::timings::TIMING_BUCKETS
        .iter()
        .zip(s.cumulative)
    {
        let _w = writeln!(out, "{name}_bucket{{le=\"{le}\"}} {n}");
    }
    let _w = writeln!(
        out,
        "{name}_bucket{{le=\"+Inf\"}} {}\n{name}_sum {}\n{name}_count {}",
        s.count, s.sum_secs, s.count
    );
}

/// The log's disk and replication timings (`calimero_log::timings`): where a write's
/// commit goes, beside `calimero_call_phase_duration_seconds{phase="commit"}`.
pub fn render_log_timings(out: &mut String) {
    use calimero_log::timings::{APPEND, SYNCED_WRITE, WAL_SYNC};
    render_timing(
        out,
        "calimero_log_wal_sync_seconds",
        "Syncs of the log's write-ahead log that make appended entries durable (one fsync, shared by every group's appends waiting at that moment).",
        &WAL_SYNC,
    );
    render_timing(
        out,
        "calimero_log_synced_write_seconds",
        "Writes to the log's store that are synced as they are made: votes, purges, snapshot rows.",
        &SYNCED_WRITE,
    );
    render_timing(
        out,
        "calimero_raft_append_seconds",
        "Appends of entries this node sent as leader, from sending to the follower's answer: the network round and the follower's own sync. Heartbeats are not counted.",
        &APPEND,
    );
}

/// The request metrics in Prometheus' text format, to follow the node's own.
pub fn render(out: &mut String) {
    let r = registry();
    let _w = writeln!(
        out,
        "# HELP process_start_time_seconds When this node's process started, in Unix seconds.\n# TYPE process_start_time_seconds gauge\nprocess_start_time_seconds {}",
        *STARTED
    );
    let _w = writeln!(
        out,
        "# HELP http_requests_total Requests answered, by method, route template and status class.\n# TYPE http_requests_total counter"
    );
    for ((method, path, status), n) in &r.requests {
        let _w = writeln!(
            out,
            "http_requests_total{{method=\"{method}\",path=\"{path}\",status=\"{status}\",group=\"{}\"}} {n}",
            group(path)
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_http_errors_total Error answers, by route group and the node's error code.\n# TYPE calimero_http_errors_total counter"
    );
    for ((group, code), n) in &r.errors {
        let _w = writeln!(
            out,
            "calimero_http_errors_total{{group=\"{group}\",code=\"{code}\"}} {n}"
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_http_requests_shed_total Client requests answered 503 at once because the node already served as many as --max-inflight-requests allows; clients retry them. Steady growth means the node is past what it can serve.\n# TYPE calimero_http_requests_shed_total counter\ncalimero_http_requests_shed_total {}",
        r.requests_shed
    );
    let (shares, refused) = crate::connections::counts();
    let _w = writeln!(
        out,
        "# HELP calimero_connections_open Connections open to this node, by the share they are held in.\n# TYPE calimero_connections_open gauge"
    );
    for c in &shares {
        let _w = writeln!(
            out,
            "calimero_connections_open{{share=\"{}\"}} {}",
            c.share, c.open
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_connections_closed_total Connections this node closed on their caller: evicted for a newcomer in a full share, or timeout.\n# TYPE calimero_connections_closed_total counter"
    );
    for c in &shares {
        for (reason, n) in [("evicted", c.evicted), ("timeout", c.timed_out)] {
            let _w = writeln!(
                out,
                "calimero_connections_closed_total{{share=\"{}\",reason=\"{reason}\"}} {n}",
                c.share
            );
        }
    }
    let _w = writeln!(
        out,
        "# HELP calimero_connections_refused_total Connections and requests refused at once because clients hold as many connections as this node takes. Steady growth means more clients than the node can hold, or callers that keep connections open.\n# TYPE calimero_connections_refused_total counter\ncalimero_connections_refused_total {refused}"
    );
    let _w = writeln!(
        out,
        "# HELP calimero_relayed_requests_total Requests this node relayed whole to a node holding the organization they name, because it holds no copy, by route template. A client follows the holder it is named after the first, so each organization or app costs about one; steady growth on one route is a client that does not follow holders.\n# TYPE calimero_relayed_requests_total counter"
    );
    for (path, n) in &r.relayed {
        let _w = writeln!(
            out,
            "calimero_relayed_requests_total{{path=\"{path}\"}} {n}"
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_org_fresh_reads_without_copy_total Fresh reads of an organization this node holds no copy of, refused rather than judged on root's mirror: a route that should relay to a holder and does not, or a request whose node stopped answering from its copy meanwhile. Steady growth is a bug.\n# TYPE calimero_org_fresh_reads_without_copy_total counter\ncalimero_org_fresh_reads_without_copy_total {}",
        r.fresh_without_copy
    );
    let _w = writeln!(
        out,
        "# HELP calimero_catch_up_failures_total Waits to catch up on a system-family group that failed within the read wait, by family (root, tenant: an organization's, session: a session group): a request answered 503, or a run put off, because this node could not tell what the group holds now, or a caller that stopped waiting. GET /ops/groups shows which group has no leader or lags.\n# TYPE calimero_catch_up_failures_total counter"
    );
    for (family, n) in &r.catch_up_failures {
        let _w = writeln!(
            out,
            "calimero_catch_up_failures_total{{family=\"{family}\"}} {n}"
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_job_nodes_refused_unprotected_scratch_total Job node attestations this node refused because the job node keeps its runs' files in the clear on a disk no mero-kms key encrypts (neither --kms-disk-evidence, memory, nor sealed scratch): no work goes to it. Anything but zero is a job node that does not keep its runs' files from the host.\n# TYPE calimero_job_nodes_refused_unprotected_scratch_total counter\ncalimero_job_nodes_refused_unprotected_scratch_total {}",
        r.job_scratch_refused
    );
    let _w = writeln!(
        out,
        "# HELP calimero_log_undecodable_entries_total Log entries this node could not decode, by log (system, app): the group stopped on each rather than skip it. Feature gates keep it at zero; anything else is a node on an older release than the log.\n# TYPE calimero_log_undecodable_entries_total counter"
    );
    for log in LogKind::ALL {
        let n = r.undecodable[log as usize];
        let _w = writeln!(
            out,
            "calimero_log_undecodable_entries_total{{log=\"{}\"}} {n}",
            log.label()
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_live_view_runs_total What happened to watched views due a run: rerun (the view ran), shared (another watch's run of the same view, arguments and caller answered it), unchanged (no frame: the client holds that answer), deferred (the node's per-second budget put it off).\n# TYPE calimero_live_view_runs_total counter"
    );
    for what in LiveView::ALL {
        let _w = writeln!(
            out,
            "calimero_live_view_runs_total{{outcome=\"{}\"}} {}",
            what.label(),
            r.live_views[what as usize]
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_system_state_bytes The root system group's state size: the bytes of its rows here, keys and values as stored.\n# TYPE calimero_system_state_bytes gauge\ncalimero_system_state_bytes {}",
        r.system_state_bytes
    );
    let mut by_family: BTreeMap<&'static str, (u64, u64)> = BTreeMap::new();
    for ((family, _), bytes) in &r.family_state_bytes {
        let e = by_family.entry(family).or_default();
        e.0 = e.0.saturating_add(*bytes);
        e.1 += 1;
    }
    let _w = writeln!(
        out,
        "# HELP calimero_system_family_state_bytes The state this node holds of each system-family group (root, every tenant group, every session group), as the bytes of each one's rows here, summed by family: how the control plane's size here grows with organizations and sessions.\n# TYPE calimero_system_family_state_bytes gauge"
    );
    for (family, (bytes, _)) in &by_family {
        let _w = writeln!(
            out,
            "calimero_system_family_state_bytes{{family=\"{family}\"}} {bytes}"
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_group_diverged The index at which this node, leading the group, last found the replica's state different from its own at the same index; present only while the latest comparison differs. Anything here is a bug or a disk fault: see the runbook.\n# TYPE calimero_group_diverged gauge"
    );
    for ((group, peer), index) in &r.diverged {
        let _w = writeln!(
            out,
            "calimero_group_diverged{{group=\"{group}\",peer=\"{peer}\"}} {index}"
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_group_divergences_total Times a leader found a replica's state newly different from its own at the same index.\n# TYPE calimero_group_divergences_total counter\ncalimero_group_divergences_total {}",
        r.divergences
    );
    let _w = writeln!(
        out,
        "# HELP calimero_group_digest_comparisons_total Comparisons of a replica's state digest with this node's, as the group's leader, that agreed or differed; one that could not tell is not counted.\n# TYPE calimero_group_digest_comparisons_total counter"
    );
    for (group, n) in &r.compared {
        let _w = writeln!(
            out,
            "calimero_group_digest_comparisons_total{{group=\"{group}\"}} {n}"
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_raft_misaddressed_total Raft messages from peers whose addressee did not check out: not_addressee (refused, 421 NOT_ADDRESSEE), no_target (accepted with a warning this release).\n# TYPE calimero_raft_misaddressed_total counter"
    );
    for reason in RaftAddressee::ALL {
        let label = reason.label();
        let n = r.raft_misaddressed.get(label).copied().unwrap_or(0);
        let _w = writeln!(
            out,
            "calimero_raft_misaddressed_total{{reason=\"{label}\"}} {n}"
        );
    }
    let _w = writeln!(
        out,
        "# HELP http_request_duration_seconds Time to a response's head, by method, route template and status class.\n# TYPE http_request_duration_seconds histogram"
    );
    for ((method, path, status), h) in &r.durations {
        let labels = format!(
            "method=\"{method}\",path=\"{path}\",status=\"{status}\",group=\"{}\"",
            group(path)
        );
        h.render(
            out,
            "http_request_duration_seconds",
            &labels,
            &DURATION_BUCKETS,
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_wasm_run_duration_seconds Wall time of the WASM runs this node made, by kind (call, view, action, timer, xcall, init, migrate), whatever became of their result.\n# TYPE calimero_wasm_run_duration_seconds histogram"
    );
    for (kind, h) in &r.wasm_runs {
        h.render(
            out,
            "calimero_wasm_run_duration_seconds",
            &format!("kind=\"{kind}\""),
            &RUN_BUCKETS,
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_call_phase_duration_seconds A logged call's time on the app's leader: run (the WASM run that built its entry) and commit (from the proposal until the entry committed and applied here).\n# TYPE calimero_call_phase_duration_seconds histogram"
    );
    for (phase, h) in CallPhase::ALL.iter().zip(&r.call_phases) {
        h.render(
            out,
            "calimero_call_phase_duration_seconds",
            &format!("phase=\"{}\"", phase.label()),
            &RUN_BUCKETS,
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_wasm_run_phase_seconds A WASM run's time by part: prepare and dispatch (a view's, before its run), store, instantiate, call (the guest's own work and its host calls) and finish.\n# TYPE calimero_wasm_run_phase_seconds histogram"
    );
    for (phase, h) in RunPhase::ALL.iter().zip(&r.run_phases) {
        h.render(
            out,
            "calimero_wasm_run_phase_seconds",
            &format!("phase=\"{}\"", phase.label()),
            &PHASE_BUCKETS,
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_sealed_request_duration_seconds Sealed envelope requests, by endpoint (handshake, exchange), from arriving to the sealed answer's head. An exchange's time less the http_request_duration_seconds of the request it carried is what the envelope cost.\n# TYPE calimero_sealed_request_duration_seconds histogram"
    );
    for (endpoint, h) in &r.sealed {
        h.render(
            out,
            "calimero_sealed_request_duration_seconds",
            &format!("endpoint=\"{endpoint}\""),
            &RUN_BUCKETS,
        );
    }
    drop(r);
    render_log_timings(out);
    let r = registry();
    let _w = writeln!(
        out,
        "# HELP calimero_http_requests_in_flight Requests being handled now, by route group.\n# TYPE calimero_http_requests_in_flight gauge"
    );
    for (group, n) in &r.in_flight {
        let _w = writeln!(
            out,
            "calimero_http_requests_in_flight{{group=\"{group}\"}} {n}"
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_http_request_bytes_total Request body bytes declared, by route group.\n# TYPE calimero_http_request_bytes_total counter"
    );
    for (group, n) in &r.request_bytes {
        let _w = writeln!(
            out,
            "calimero_http_request_bytes_total{{group=\"{group}\"}} {n}"
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_http_response_bytes_total Response body bytes of a known length, by route group.\n# TYPE calimero_http_response_bytes_total counter"
    );
    for (group, n) in &r.response_bytes {
        let _w = writeln!(
            out,
            "calimero_http_response_bytes_total{{group=\"{group}\"}} {n}"
        );
    }
}

/// One Raft group as this node sees it, for the `calimero_group_*` gauges.
pub struct RaftSample {
    /// `system`, or the app group's number (never the app's id).
    pub group: String,
    pub term: u64,
    pub leader: bool,
    /// Entries in this node's log it has not applied yet.
    pub apply_lag: u64,
    /// Since a quorum last acknowledged this leader, in milliseconds.
    pub quorum_ack_ms: Option<u64>,
    /// On a leader: each follower's distance behind this node's log.
    pub follower_lag: Vec<(u64, u64)>,
    /// The index this node's latest snapshot covers.
    pub snapshot: Option<u64>,
    /// Whether this node's Raft core of the group has stopped (it restarts
    /// from the disk on its own; `calimero_log::RESTART_FIRST`).
    pub stopped: bool,
    /// How many times this node tried to restart the group's core.
    pub restarts: u64,
    /// How many times this node cut the log past what was still needed, by who needed it.
    pub holds_broken: [(&'static str, u64); 3],
}

/// Read `g`'s Raft metrics; `status` says whether this node counts as its leader.
pub fn raft_sample<M: calimero_log::Machine>(
    group: String,
    g: &calimero_log::Group<M>,
    status: &calimero_log::Status,
) -> RaftSample {
    let m = g.metrics();
    let last = m.last_log_index.unwrap_or(0);
    let applied = m.last_applied.map_or(0, |l| l.index);
    let follower_lag = m
        .replication
        .iter()
        .filter(|_| status.is_leader)
        .flatten()
        .filter(|(peer, _)| Some(**peer) != status.leader)
        .map(|(peer, matched)| (*peer, last.saturating_sub(matched.map_or(0, |l| l.index))))
        .collect();
    RaftSample {
        group,
        term: m.current_term,
        leader: status.is_leader,
        apply_lag: last.saturating_sub(applied),
        quorum_ack_ms: if status.is_leader {
            g.quorum_ack_age()
                .map(|age| u64::try_from(age.as_millis()).unwrap_or(u64::MAX))
        } else {
            None
        },
        follower_lag,
        snapshot: m.snapshot.map(|l| l.index),
        stopped: status.stopped.is_some(),
        restarts: status.restarts,
        holds_broken: g.holds_broken(),
    }
}

/// The `calimero_group_*` Raft gauges for `samples`.
pub fn render_raft(out: &mut String, samples: &[RaftSample]) {
    let family = |out: &mut String, name: &str, help: &str| {
        let _w = writeln!(out, "# HELP {name} {help}\n# TYPE {name} gauge");
    };
    family(
        out,
        "calimero_group_term",
        "The group's Raft term here; a change is an election.",
    );
    for s in samples {
        let _w = writeln!(
            out,
            "calimero_group_term{{group=\"{}\"}} {}",
            s.group, s.term
        );
    }
    family(
        out,
        "calimero_group_leader",
        "1 when this node leads the group.",
    );
    for s in samples {
        let _w = writeln!(
            out,
            "calimero_group_leader{{group=\"{}\"}} {}",
            s.group,
            u8::from(s.leader)
        );
    }
    family(
        out,
        "calimero_group_apply_lag",
        "Entries in this node's log of the group not applied yet.",
    );
    for s in samples {
        let _w = writeln!(
            out,
            "calimero_group_apply_lag{{group=\"{}\"}} {}",
            s.group, s.apply_lag
        );
    }
    family(
        out,
        "calimero_group_follower_lag",
        "On the group's leader: entries a follower is behind.",
    );
    for s in samples {
        for (peer, lag) in &s.follower_lag {
            let _w = writeln!(
                out,
                "calimero_group_follower_lag{{group=\"{}\",peer=\"{peer}\"}} {lag}",
                s.group
            );
        }
    }
    family(
        out,
        "calimero_group_quorum_ack_age_seconds",
        "On the group's leader: seconds since a quorum last acknowledged it.",
    );
    for s in samples {
        if let Some(ms) = s.quorum_ack_ms {
            let _w = writeln!(
                out,
                "calimero_group_quorum_ack_age_seconds{{group=\"{}\"}} {}",
                s.group,
                ms as f64 / 1000.0
            );
        }
    }
    family(
        out,
        "calimero_group_stopped",
        "1 while this node's Raft core of the group is stopped (a write the disk refused, a machine that panicked, an entry it could not apply): it restarts from the disk, waiting longer each time it stops again.",
    );
    for s in samples {
        let _w = writeln!(
            out,
            "calimero_group_stopped{{group=\"{}\"}} {}",
            s.group,
            u8::from(s.stopped)
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_group_restarts_total Times this node restarted its Raft core of the group after it stopped, since the group started here.\n# TYPE calimero_group_restarts_total counter"
    );
    for s in samples {
        let _w = writeln!(
            out,
            "calimero_group_restarts_total{{group=\"{}\"}} {}",
            s.group, s.restarts
        );
    }
    let _w = writeln!(
        out,
        "# HELP calimero_group_log_holds_broken_total Times this node cut the group's log past what was still needed, since more was kept than may be, since the group started here, by who needed it: `snapshot` (a follower being sent one), `follower` or `backup`.\n# TYPE calimero_group_log_holds_broken_total counter"
    );
    for s in samples {
        for (reason, broken) in s.holds_broken {
            let _w = writeln!(
                out,
                "calimero_group_log_holds_broken_total{{group=\"{}\",reason=\"{reason}\"}} {broken}",
                s.group
            );
        }
    }
    family(
        out,
        "calimero_group_snapshot_index",
        "The index this node's latest snapshot of the group covers.",
    );
    for s in samples {
        if let Some(i) = s.snapshot {
            let _w = writeln!(
                out,
                "calimero_group_snapshot_index{{group=\"{}\"}} {i}",
                s.group
            );
        }
    }
}

/// Disk the files under `path` take, at most `depth` directories down: their
/// allocated blocks, as `du` counts (and v1's `storage_disk_usage_bytes`
/// did); 0 when it does not exist.
#[must_use]
pub fn disk_usage(path: &std::path::Path, depth: u8) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_file() => allocated(&m),
            Ok(m) if m.is_dir() && depth > 0 => disk_usage(&e.path(), depth - 1),
            _ => 0,
        })
        .sum()
}

#[cfg(unix)]
fn allocated(m: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    m.blocks().saturating_mul(512)
}

#[cfg(not(unix))]
fn allocated(m: &std::fs::Metadata) -> u64 {
    m.len()
}

/// How long a disk sample serves scrapes: v1 sampled every 30 s too.
const DISK_SAMPLE_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// Per data directory: the last `(datastore, snapshots)` disk sample and when
/// it was taken.
type DiskSamples = BTreeMap<std::path::PathBuf, (Instant, (u64, u64))>;
static DISK: Mutex<DiskSamples> = Mutex::new(BTreeMap::new());

/// `(datastore, snapshots)` disk use under `data_dir`, walked on a blocking
/// thread at most once per `DISK_SAMPLE_EVERY`, never on an async worker.
pub async fn disk_sample(data_dir: &std::path::Path) -> (u64, u64) {
    let cached = DISK
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(data_dir)
        .copied();
    if let Some((at, sample)) = cached {
        if at.elapsed() < DISK_SAMPLE_EVERY {
            return sample;
        }
    }
    let dir = data_dir.to_owned();
    let sample = tokio::task::spawn_blocking(move || {
        (
            disk_usage(&dir.join("store"), 1),
            disk_usage(&dir.join("snapshots"), 2),
        )
    })
    .await
    .unwrap_or_default();
    let _old = DISK
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(data_dir.to_owned(), (Instant::now(), sample));
    sample
}

/// v1's node gauges: `merod_build_info` (`peer_id` is the node id; the node has
/// no libp2p identity) and `storage_disk_usage_bytes` per store
/// (`datastore` is the sealed RocksDB store: log, state and blobs), from
/// [`disk_sample`].
pub fn render_node(out: &mut String, node_id: u64, (datastore, snapshots): (u64, u64)) {
    let _w = writeln!(
        out,
        "# HELP merod_build_info Always 1, labelled with this node's version and id.\n# TYPE merod_build_info gauge\nmerod_build_info{{version=\"{}\",peer_id=\"{node_id}\"}} 1",
        env!("CALIMERO_RELEASE_VERSION")
    );
    let _w = writeln!(
        out,
        "# HELP storage_disk_usage_bytes Disk this node's stores take (allocated blocks), by store.\n# TYPE storage_disk_usage_bytes gauge\nstorage_disk_usage_bytes{{store=\"datastore\"}} {datastore}\nstorage_disk_usage_bytes{{store=\"snapshots\"}} {snapshots}",
    );
}

/// Clock ticks per second in `/proc/self/stat` (`USER_HZ`, 100 on Linux).
#[cfg(target_os = "linux")]
const USER_HZ: f64 = 100.0;

/// User plus system CPU seconds from a `/proc/self/stat` line.
#[cfg(target_os = "linux")]
fn parse_cpu_seconds(stat: &str) -> Option<f64> {
    let (_, rest) = stat.rsplit_once(')')?;
    let mut fields = rest.split_whitespace().skip(11);
    let utime: u64 = fields.next()?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    Some(utime.saturating_add(stime) as f64 / USER_HZ)
}

/// The node's database memory (`calimero_log::Engine::memory`): one block cache and one
/// memtable budget shared by every group, set by `--block-cache-mib` and
/// `--write-buffer-mib`.
pub fn render_db_memory(out: &mut String, m: &calimero_log::store::DbMemory) {
    for (name, help, value) in [
        (
            "calimero_db_block_cache_bytes",
            "The node database's block cache in use, every group's together; at most --block-cache-mib.",
            m.block_cache_bytes,
        ),
        (
            "calimero_db_block_cache_pinned_bytes",
            "Of the block cache, the blocks pinned: level 0's index and filter blocks, and those open iterators hold.",
            m.block_cache_pinned_bytes,
        ),
        (
            "calimero_db_memtable_bytes",
            "The node database's memtables, every group's together; flushed past --write-buffer-mib.",
            m.memtable_bytes,
        ),
        (
            "calimero_db_table_readers_bytes",
            "The node database's table readers' memory outside the block cache.",
            m.table_readers_bytes,
        ),
        (
            "calimero_db_wal_bytes",
            "The node database's write-ahead log files on disk, every group's together.",
            m.wal_bytes,
        ),
    ] {
        let _w = writeln!(
            out,
            "# HELP {name} {help}\n# TYPE {name} gauge\n{name} {value}"
        );
    }
}

/// v1's `process_*` gauges, read from `/proc/self` at each scrape (Linux
/// only; elsewhere only `process_start_time_seconds`, from [`render`]).
pub fn render_process(out: &mut String) {
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let field = |name: &str| {
            status
                .lines()
                .find_map(|l| l.strip_prefix(name))
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|v| v.parse::<u64>().ok())
        };
        let gauge = |out: &mut String, name: &str, help: &str, value: Option<u64>| {
            if let Some(value) = value {
                let _w = writeln!(
                    out,
                    "# HELP {name} {help}\n# TYPE {name} gauge\n{name} {value}"
                );
            }
        };
        gauge(
            out,
            "process_resident_memory_bytes",
            "Resident memory, in bytes.",
            field("VmRSS:").map(|kb| kb.saturating_mul(1024)),
        );
        gauge(
            out,
            "process_virtual_memory_bytes",
            "Virtual memory, in bytes.",
            field("VmSize:").map(|kb| kb.saturating_mul(1024)),
        );
        gauge(
            out,
            "process_threads",
            "Threads of this process.",
            field("Threads:"),
        );
        // `read_dir` holds one descriptor of its own on the directory it lists.
        let fds = std::fs::read_dir("/proc/self/fd")
            .ok()
            .map(|d| (d.flatten().count() as u64).saturating_sub(1));
        gauge(out, "process_open_fds", "Open file descriptors.", fds);
        gauge(
            out,
            "process_max_fds",
            "File descriptors this process may open.",
            Some(crate::connections::open_files()),
        );
        if let Some(cpu) = std::fs::read_to_string("/proc/self/stat")
            .ok()
            .as_deref()
            .and_then(parse_cpu_seconds)
        {
            let _w = writeln!(
                out,
                "# HELP process_cpu_seconds_total User and system CPU time, in seconds.\n# TYPE process_cpu_seconds_total counter\nprocess_cpu_seconds_total {cpu}"
            );
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = out;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The router's route templates, read from its source and the sources of
    /// the area routers it merges.
    fn router_templates() -> Vec<&'static str> {
        let source = include_str!("api.rs");
        let router = &source[source.find("pub fn router(").unwrap()..];
        let areas = crate::api::AREA_SOURCES
            .iter()
            .map(|(_, src)| &src[src.find("fn routes()").unwrap()..]);
        std::iter::once(router)
            .chain(areas)
            .flat_map(|r| r.split(".route(").skip(1))
            .filter_map(|r| r.trim_start().strip_prefix('"')?.split('"').next())
            .collect()
    }

    #[test]
    fn the_broken_holds_render_by_who_held_the_log() {
        let mut out = String::new();
        let sample = RaftSample {
            group: "7".to_owned(),
            term: 1,
            leader: true,
            apply_lag: 0,
            quorum_ack_ms: None,
            follower_lag: Vec::new(),
            snapshot: None,
            stopped: false,
            restarts: 0,
            holds_broken: [("snapshot", 0), ("follower", 2), ("backup", 1)],
        };
        render_raft(&mut out, &[sample]);
        for (reason, count) in [("snapshot", 0), ("follower", 2), ("backup", 1)] {
            let line = format!(
                "calimero_group_log_holds_broken_total{{group=\"7\",reason=\"{reason}\"}} {count}\n"
            );
            assert!(out.contains(&line), "{line}{out}");
        }
    }

    #[test]
    fn the_wal_gauge_renders_beside_the_memtables() {
        let mut out = String::new();
        let m = calimero_log::store::DbMemory {
            memtable_bytes: 3,
            wal_bytes: 4096,
            ..Default::default()
        };
        render_db_memory(&mut out, &m);
        assert!(
            out.contains("# TYPE calimero_db_wal_bytes gauge\ncalimero_db_wal_bytes 4096\n"),
            "{out}"
        );
        assert!(out.contains("calimero_db_memtable_bytes 3\n"), "{out}");
    }

    #[test]
    fn every_route_the_router_serves_has_a_group() {
        let templates = router_templates();
        assert!(templates.len() > 50, "{templates:?}");
        let other: Vec<_> = templates.iter().filter(|t| group(t) == "other").collect();
        assert!(other.is_empty(), "routes without a group: {other:?}");
    }

    #[test]
    fn a_comparison_that_could_tell_is_counted_and_one_that_could_not_is_not() {
        use calimero_log::Comparison;
        let (group, peer) = (u64::MAX - 7, 2);
        let count = || {
            let mut out = String::new();
            render(&mut out);
            let series = format!("calimero_group_digest_comparisons_total{{group=\"{group}\"}} ");
            out.lines()
                .find_map(|l| l.strip_prefix(&series)?.parse::<u64>().ok())
        };
        digest_compared(group, peer, Comparison::Unknown);
        assert_eq!(count(), None);
        digest_compared(group, peer, Comparison::Agree { index: 1 });
        digest_compared(group, peer, Comparison::Agree { index: 2 });
        assert_eq!(count(), Some(2));
    }

    /// Root's state size is root's: a tenant or session group's size, which every node notes
    /// for each one it hosts, leaves `calimero_system_state_bytes` alone and adds to its
    /// family's sum instead. Before, each group's checkpoint overwrote the one gauge, so it
    /// showed whichever group checkpointed last.
    #[test]
    fn a_tenants_size_leaves_roots_and_sums_into_its_family() {
        let value = |series: &str| {
            let mut out = String::new();
            render(&mut out);
            out.lines()
                .find_map(|l| l.strip_prefix(&format!("{series} "))?.parse::<u64>().ok())
        };
        system_state_bytes("root", String::new(), 9_000);
        system_state_bytes("tenant", "metrics-test-a".into(), 300);
        system_state_bytes("tenant", "metrics-test-b".into(), 200);
        system_state_bytes("tenant", "metrics-test-a".into(), 400);
        assert_eq!(value("calimero_system_state_bytes"), Some(9_000));
        let tenants = value("calimero_system_family_state_bytes{family=\"tenant\"}").unwrap();
        assert!(
            tenants >= 600,
            "the two tenants' last sizes, summed: {tenants}"
        );
        forget_family_state("tenant", "metrics-test-a");
        forget_family_state("tenant", "metrics-test-b");
        let after = value("calimero_system_family_state_bytes{family=\"tenant\"}").unwrap_or(0);
        assert_eq!(tenants - after, 600, "a dropped group no longer counts");
    }

    #[test]
    fn a_body_counts_at_most_the_sealed_cap() {
        let cap = calimero_sealed::server::MAX_SEALED_BYTES as u64;
        assert_eq!(body_bytes(Some(u64::MAX)), cap);
        assert_eq!(body_bytes(Some(12)), 12);
        assert_eq!(body_bytes(None), 0);
    }

    #[test]
    fn every_route_template_has_a_group_and_ids_never_become_labels() {
        assert_eq!(group("/apps/{app}/intents"), "calls");
        assert_eq!(group("/apps/{app}/views"), "views");
        assert_eq!(group("/apps/{app}/presence/stream"), "streams");
        assert_eq!(group("/apps/{app}/export/{reference}"), "apps");
        assert_eq!(group("/auth/passkey/login/finish"), "sign_in");
        assert_eq!(group("/auth/passkeys/add/begin"), "account");
        assert_eq!(group("/auth/passkeys/{cred}"), "account");
        assert_eq!(group("/auth/apikeys/{key}"), "account");
        assert_eq!(group("/orgs/{org}/teams/{team}"), "orgs");
        assert_eq!(group("/invites/{token}/redeem"), "orgs");
        assert_eq!(group("/internal/raft"), "raft");
        assert_eq!(group("/internal/raft-batch"), "raft");
        assert_eq!(group("/internal/system/index"), "internal");
        assert_eq!(group("/ops/metrics"), "ops");
        // Who may install packages is a packages question.
        assert_eq!(group("/deployers/{key}"), "packages");
        assert_eq!(group("/deployments/{id}/orgs"), "packages");
        assert_eq!(group("/consent/{request}/result"), "consent");
        assert_eq!(group("/releases"), "attestation");
        assert_eq!(group("/sign-up/invites/{key}"), "sign_in");
        assert_eq!(group("/ops/sign-up"), "ops");
        assert_eq!(group("/recover/holder"), "ops");
        assert_eq!(group("/publishers/{signer}"), "packages");
    }

    #[test]
    fn only_the_nodes_own_codes_become_labels() {
        assert_eq!(code_label("QUOTA_EXCEEDED"), "QUOTA_EXCEEDED");
        assert_eq!(code_label("TOO_LARGE"), "TOO_LARGE");
        assert_eq!(code_label("no such app"), "OTHER");
        assert_eq!(code_label(""), "OTHER");
        assert_eq!(code_label(&"A".repeat(41)), "OTHER");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cpu_seconds_sum_utime_and_stime_whatever_the_command_name() {
        let stat = "42 (merod) S 1 42 42 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 8 0";
        assert_eq!(parse_cpu_seconds(stat), Some(3.0));
        let odd = "42 (a) b (c) S 1 42 42 0 -1 4194560 100 0 0 0 7 3 0 0 20 0 8 0";
        assert_eq!(parse_cpu_seconds(odd), Some(0.1));
        assert_eq!(parse_cpu_seconds("42 (merod) S 1 42"), None);
        let own = std::fs::read_to_string("/proc/self/stat").unwrap();
        assert!(parse_cpu_seconds(&own).is_some());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_start_time_is_boot_time_plus_the_processs_start_ticks() {
        let stat = "42 (a) b) S 1 42 42 0 -1 4194560 100 0 0 0 7 3 0 0 20 0 8 0 250 0";
        assert_eq!(start_time(stat, "cpu 1 2\nbtime 1000\n"), Some(1002.5));
        assert_eq!(start_time(stat, "cpu 1 2\n"), None);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let own = linux_start_time().unwrap();
        assert!(own <= now + 1.0 && own > now - 86_400.0 * 365.0, "{own}");
    }

    #[test]
    fn statuses_are_labelled_by_class() {
        assert_eq!(status_class(200), "2xx");
        assert_eq!(status_class(404), "4xx");
        assert_eq!(status_class(503), "5xx");
        assert_eq!(status_class(42), "unknown");
    }

    #[test]
    fn disk_usage_counts_nested_files_by_their_blocks() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), vec![1_u8; 64 * 1024]).unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/b"), vec![1_u8; 64 * 1024]).unwrap();
        assert!(disk_usage(dir.path(), 1) >= 128 * 1024);
        assert!(disk_usage(dir.path(), 0) < 128 * 1024, "depth 0 skips sub/");
        assert_eq!(disk_usage(&dir.path().join("missing"), 1), 0);
    }

    fn tracked(route: &str, handler: axum::routing::MethodRouter) -> axum::Router {
        axum::Router::new()
            .route(route, handler)
            .route_layer(axum::middleware::from_fn(track))
    }

    #[tokio::test]
    async fn a_declared_length_can_neither_overflow_nor_wrap_the_byte_counters() {
        use tower::ServiceExt as _;
        let app = tracked("/health", axum::routing::get(|| async { "ok" }));
        for _ in 0..3 {
            let request = Request::builder()
                .uri("/health")
                .header(axum::http::header::CONTENT_LENGTH, i64::MAX.to_string())
                .body(axum::body::Body::empty())
                .unwrap();
            let answer = app.clone().oneshot(request).await.unwrap();
            assert_eq!(answer.status(), 200);
        }
        let r = registry();
        let bytes = r.request_bytes.get("health").copied().unwrap_or(0);
        assert!(
            bytes <= 3 * calimero_sealed::server::MAX_SEALED_BYTES as u64,
            "{bytes}"
        );
        assert_eq!(r.in_flight.get("health").copied(), Some(0));
    }

    #[tokio::test]
    async fn a_dropped_request_leaves_nothing_in_flight_and_counts_as_cancelled() {
        use tower::ServiceExt as _;
        let app = tracked(
            "/attestation",
            axum::routing::get(std::future::pending::<&'static str>),
        );
        let request = Request::builder()
            .uri("/attestation")
            .body(axum::body::Body::empty())
            .unwrap();
        let waited =
            tokio::time::timeout(std::time::Duration::from_millis(20), app.oneshot(request)).await;
        assert!(waited.is_err(), "the handler never answers");
        let r = registry();
        assert_eq!(r.in_flight.get("attestation").copied(), Some(0));
        let key = ("GET".to_owned(), "/attestation".to_owned(), "cancelled");
        assert_eq!(r.requests.get(&key).copied(), Some(1));
        assert_eq!(r.durations.get(&key).map(|h| h.count), Some(1));
    }

    #[test]
    fn a_histogram_counts_each_observation_in_every_bucket_at_or_above_it() {
        let mut h = Histogram::default();
        h.observe(&DURATION_BUCKETS, 0.003);
        h.observe(&DURATION_BUCKETS, 0.5);
        h.observe(&DURATION_BUCKETS, 60.0);
        assert_eq!(h.buckets.first(), Some(&0)); // ≤ 1 ms
        assert_eq!(h.buckets.get(2), Some(&1)); // ≤ 4 ms
        assert_eq!(h.buckets.get(9), Some(&2)); // ≤ 512 ms
        assert_eq!(h.buckets.last(), Some(&2)); // ≤ 16 s: the 60 s one is only in +Inf
        assert_eq!(h.count, 3);
    }
}
