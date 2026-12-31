//! Test hooks (feature `testing`, never in a release build).

use std::cell::Cell;
use std::sync::Mutex;
use std::time::Duration;

/// The tag of the state rows that hold a blob record.
pub const BLOB_ROWS: u8 = crate::app::rows::CBLOB;

thread_local! {
    static IDENTITY_KEYS_DERIVED: Cell<u64> = const { Cell::new(0) };
}

pub(crate) fn identity_key_derived() {
    IDENTITY_KEYS_DERIVED.with(|n| n.set(n.get() + 1));
}

/// How many times this thread derived a cluster's identity key; on a current-thread runtime
/// that is every node of the test.
#[must_use]
pub fn identity_keys_derived() -> u64 {
    IDENTITY_KEYS_DERIVED.with(Cell::get)
}

/// How long the hand-over of a stopping node took, by public URL ([`hand_over_took`]).
static HAND_OVERS: PerNode<Duration> = PerNode::new();

pub(crate) fn handed_on(public_url: &str, took: Duration) {
    HAND_OVERS.set(public_url, took);
}

/// How long the node at `public_url` took to hand its leads on, the last time it stopped.
pub fn hand_over_took(public_url: &str) -> Option<Duration> {
    HAND_OVERS.get(public_url)
}

/// How many groups a stopping node asks for at once, by public URL ([`ask_at_once`]).
static ASKED_AT_ONCE: PerNode<usize> = PerNode::new();

/// Have the node at `public_url` hand on `groups` at a time as it stops, so that a few groups are
/// many more than it asks for at once.
pub fn ask_at_once(public_url: &str, groups: usize) {
    ASKED_AT_ONCE.set(public_url, groups);
}

pub(crate) fn asked_at_once(public_url: &str) -> Option<usize> {
    ASKED_AT_ONCE.get(public_url)
}

/// Nodes whose `/attestation` answers late, by public URL.
static SLOW_ATTESTATION: Mutex<Vec<(String, Duration)>> = Mutex::new(Vec::new());

/// Make the node at `public_url` answer `/attestation` only after `delay`, as
/// a TDX node does while it fetches Intel's collateral, so a test sees peers
/// attest each other more slowly than a Raft RPC may take.
pub fn slow_attestation(public_url: &str, delay: Duration) {
    if let Ok(mut s) = SLOW_ATTESTATION.lock() {
        s.retain(|(u, _)| u != public_url);
        s.push((public_url.to_owned(), delay));
    }
}

/// Nodes whose `/attestation` has no room for another quote, by public URL.
static BUSY_ATTESTATION: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Make the node at `public_url` answer `/attestation` as one whose quote queue is full, or
/// (`busy` false) as before.
pub fn busy_attestation(public_url: &str, busy: bool) {
    toggle(&BUSY_ATTESTATION, public_url, busy);
}

/// Whether [`busy_attestation`] is on for the node at `public_url`.
pub(crate) fn attestation_busy(public_url: &str) -> bool {
    is_on(&BUSY_ATTESTATION, public_url)
}

/// The delay [`slow_attestation`] set for the node at `public_url`.
pub(crate) fn attestation_delay(public_url: &str) -> Option<Duration> {
    SLOW_ATTESTATION
        .lock()
        .ok()?
        .iter()
        .find(|(u, _)| u == public_url)
        .map(|(_, d)| *d)
}

/// Clock sources nodes report in place of their host's, by public URL.
static CLOCK_SOURCES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Make the node at `public_url` report `source` (`"tsc"`, `"kvm-clock"`) as its clock
/// source, in its answer to `internal/clock` and in its own check for the `auto` read
/// lease, in place of the host's `current_clocksource`, which every node of an in-process
/// cluster shares. `None` lifts it.
pub fn report_clock_source(public_url: &str, source: Option<&str>) {
    if let Ok(mut c) = CLOCK_SOURCES.lock() {
        c.retain(|(u, _)| u != public_url);
        if let Some(s) = source {
            c.push((public_url.to_owned(), s.to_owned()));
        }
    }
}

/// The clock source [`report_clock_source`] set for the node at `public_url`.
pub(crate) fn reported_clock_source(public_url: &str) -> Option<String> {
    CLOCK_SOURCES
        .lock()
        .ok()?
        .iter()
        .find(|(u, _)| u == public_url)
        .map(|(_, s)| s.clone())
}

/// How often nodes ask the others for their clock source, by public URL, in place of
/// `CLOCK_ASK_EVERY`.
static CLOCK_ASKS: Mutex<Vec<(String, Duration)>> = Mutex::new(Vec::new());

/// Make the node at `public_url` ask each other node for its clock source every `every`
/// instead of `node::CLOCK_ASK_EVERY` (a minute), so a test sees a change within seconds.
pub fn ask_clock_sources_every(public_url: &str, every: Duration) {
    if let Ok(mut c) = CLOCK_ASKS.lock() {
        c.retain(|(u, _)| u != public_url);
        c.push((public_url.to_owned(), every));
    }
}

/// The interval [`ask_clock_sources_every`] set for the node at `public_url`.
pub(crate) fn clock_ask_every(public_url: &str) -> Option<Duration> {
    CLOCK_ASKS
        .lock()
        .ok()?
        .iter()
        .find(|(u, _)| u == public_url)
        .map(|(_, d)| *d)
}

/// How long a clock answer counts for nodes, by public URL, in place of `CLOCK_ANSWER_LASTS`.
static CLOCK_LASTS: PerNode<Duration> = PerNode::new();

/// Make an answer about a clock source count for `lasts` at the node at `public_url`.
pub fn clock_answers_last(public_url: &str, lasts: Duration) {
    CLOCK_LASTS.set(public_url, lasts);
}

pub(crate) fn clock_answer_lasts(public_url: &str) -> Option<Duration> {
    CLOCK_LASTS.get(public_url)
}

/// Nodes that name another in their answer to `internal/clock`, by public URL.
static CLOCK_ANSWERED_AS: PerNode<Option<u64>> = PerNode::new();

/// Make the node at `public_url` answer `internal/clock` as node `id`; `None` lifts it.
pub fn answer_clock_as(public_url: &str, id: Option<u64>) {
    CLOCK_ANSWERED_AS.set(public_url, id);
}

/// Who asked for a clock source, and whether that answer may go.
type ClockAsks = Vec<(u64, bool)>;

/// Nodes that hold back their answers to `internal/clock`, by public URL.
static CLOCK_ANSWERS_HELD: Mutex<Vec<(String, ClockAsks)>> = Mutex::new(Vec::new());

/// Hold back each answer the node at `public_url` gives to `internal/clock` from now on, until
/// `hold` is `false` or [`let_clock_answers_go`]; its clock source is read before.
pub fn hold_clock_answers(public_url: &str, hold: bool) {
    if let Ok(mut h) = CLOCK_ANSWERS_HELD.lock() {
        h.retain(|(u, _)| u != public_url);
        if hold {
            h.push((public_url.to_owned(), Vec::new()));
        }
    }
}

/// Let the answers held back so far at the node at `public_url` go, and no later one.
pub fn let_clock_answers_go(public_url: &str) {
    if let Ok(mut h) = CLOCK_ANSWERS_HELD.lock() {
        for (_, asks) in h.iter_mut().filter(|(u, _)| u == public_url) {
            asks.iter_mut().for_each(|(_, goes)| *goes = true);
        }
    }
}

/// How often node `asker` asked the node at `public_url` for its clock source since
/// [`hold_clock_answers`].
#[must_use]
pub fn clock_asks(public_url: &str, asker: u64) -> usize {
    CLOCK_ANSWERS_HELD.lock().map_or(0, |h| {
        let asks = h.iter().filter(|(u, _)| u == public_url);
        asks.flat_map(|(_, a)| a)
            .filter(|(by, _)| *by == asker)
            .count()
    })
}

pub(crate) async fn clock_answer_goes(public_url: &str, asker: u64) {
    let nth = CLOCK_ANSWERS_HELD.lock().ok().and_then(|mut h| {
        let (_, asks) = h.iter_mut().find(|(u, _)| u == public_url)?;
        asks.push((asker, false));
        Some(asks.len() - 1)
    });
    let Some(nth) = nth else { return };
    let held = || {
        CLOCK_ANSWERS_HELD.lock().is_ok_and(|h| {
            let asks = h.iter().find(|(u, _)| u == public_url);
            asks.and_then(|(_, a)| a.get(nth))
                .is_some_and(|(_, goes)| !goes)
        })
    };
    while held() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

pub(crate) fn clock_answered_as(public_url: &str) -> Option<u64> {
    CLOCK_ANSWERED_AS.get(public_url).flatten()
}

/// Nodes that advertise an older cluster version than this build's, by public URL.
static ADVERTISED_VERSION: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Make the node at `public_url` advertise `version` as the newest cluster version it
/// supports (its `/health`, and its own count when it raises the logged version), as a
/// node still on that release does, so a test holds the cluster below a feature this
/// build brings. `None` lifts it. Set it in `Cluster::start_with`'s `configure`, before
/// the node starts, so the cluster is never raised past it.
pub fn advertise_cluster_version(public_url: &str, version: Option<&str>) {
    if let Ok(mut a) = ADVERTISED_VERSION.lock() {
        a.retain(|(u, _)| u != public_url);
        if let Some(v) = version {
            a.push((public_url.to_owned(), v.to_owned()));
        }
    }
}

/// The version [`advertise_cluster_version`] set for the node at `public_url`.
pub fn advertised_cluster_version(public_url: &str) -> Option<String> {
    ADVERTISED_VERSION
        .lock()
        .ok()?
        .iter()
        .find(|(u, _)| u == public_url)
        .map(|(_, v)| v.clone())
}

/// Nodes whose quotes take long, by public URL.
static SLOW_QUOTES: Mutex<Vec<(String, Duration)>> = Mutex::new(Vec::new());

/// Make each quote of the node at `public_url` take `delay` on the thread that
/// makes it (`std::thread::sleep`), as a TDX quote blocks in the kernel for
/// about a second, so a test sees what a quote holds while it runs. Unlike
/// [`slow_attestation`], which waits asynchronously before the quote.
pub fn slow_quotes(public_url: &str, delay: Duration) {
    if let Ok(mut s) = SLOW_QUOTES.lock() {
        s.retain(|(u, _)| u != public_url);
        s.push((public_url.to_owned(), delay));
    }
}

/// The delay [`slow_quotes`] set for the node at `public_url`.
pub(crate) fn quote_delay(public_url: &str) -> Option<Duration> {
    SLOW_QUOTES
        .lock()
        .ok()?
        .iter()
        .find(|(u, _)| u == public_url)
        .map(|(_, d)| *d)
}

/// Nodes whose component compiles take long, by public URL.
static SLOW_COMPILES: Mutex<Vec<(String, Duration)>> = Mutex::new(Vec::new());

/// Make each compile a package install or bundle upload runs on the node at
/// `public_url` take `delay` more on the thread that compiles it
/// (`std::thread::sleep`), as cranelift holds its thread for seconds on a large
/// (componentize-js) component, so a test sees what a compile holds while it runs.
pub fn slow_compiles(public_url: &str, delay: Duration) {
    if let Ok(mut s) = SLOW_COMPILES.lock() {
        s.retain(|(u, _)| u != public_url);
        s.push((public_url.to_owned(), delay));
    }
}

/// The delay [`slow_compiles`] set for the node at `public_url`.
pub(crate) fn compile_delay(public_url: &str) -> Option<Duration> {
    SLOW_COMPILES
        .lock()
        .ok()?
        .iter()
        .find(|(u, _)| u == public_url)
        .map(|(_, d)| *d)
}

/// Nodes whose first preparing of a component takes long, by public URL.
static SLOW_PREPARES: Mutex<Vec<(String, Duration)>> = Mutex::new(Vec::new());

/// Make each preparing of a component the node at `public_url` has not prepared yet (its
/// bytes fetched and compiled, `Node::prepared_for`) wait `delay` first, as fetching,
/// verifying and compiling a release does on a loaded machine, so a test sees what a
/// request that prepares a component on its way waits for.
pub fn slow_prepares(public_url: &str, delay: Duration) {
    if let Ok(mut s) = SLOW_PREPARES.lock() {
        s.retain(|(u, _)| u != public_url);
        s.push((public_url.to_owned(), delay));
    }
}

/// The delay [`slow_prepares`] set for the node at `public_url`.
pub(crate) fn prepare_delay(public_url: &str) -> Option<Duration> {
    SLOW_PREPARES
        .lock()
        .ok()?
        .iter()
        .find(|(u, _)| u == public_url)
        .map(|(_, d)| *d)
}

/// Nodes whose relay waits a test's time for a holder's answer instead of
/// [`crate::api::relay::RELAY_TIMEOUT`], by public URL.
static RELAY_TIMEOUTS: Mutex<Vec<(String, Duration)>> = Mutex::new(Vec::new());

/// Make the node at `public_url` give up on a holder it relays to after `timeout`, so a test
/// sees a slow holder without slowing every other request in its cluster.
pub fn relay_timeout(public_url: &str, timeout: Duration) {
    if let Ok(mut t) = RELAY_TIMEOUTS.lock() {
        t.retain(|(u, _)| u != public_url);
        t.push((public_url.to_owned(), timeout));
    }
}

/// Nodes that wait a test's time for a node to leave the system group instead of
/// [`crate::node::SYSTEM_WRITE_TIMEOUT`], by public URL.
static LEAVE_WAITS: PerNode<Duration> = PerNode::new();

/// Make the node at `public_url` answer a removal whose change does not commit after `wait`.
pub fn leave_wait(public_url: &str, wait: Duration) {
    LEAVE_WAITS.set(public_url, wait);
}

/// The wait [`leave_wait`] set for the node at `public_url`.
pub(crate) fn leave_wait_override(public_url: &str) -> Option<Duration> {
    LEAVE_WAITS.get(public_url)
}

/// The timeout [`relay_timeout`] set for the node at `public_url`.
pub(crate) fn relay_timeout_override(public_url: &str) -> Option<Duration> {
    RELAY_TIMEOUTS
        .lock()
        .ok()?
        .iter()
        .find(|(u, _)| u == public_url)
        .map(|(_, t)| *t)
}

/// Nodes whose shared HTTP client (peers, job nodes, attestation) has a test's timeout
/// instead of [`crate::node::SHARED_HTTP_TIMEOUT`], by data directory: a test's own
/// temporary directory, where a public URL's port can be handed to a later test's node.
static SHARED_HTTP_TIMEOUT: Mutex<Vec<(std::path::PathBuf, Duration)>> = Mutex::new(Vec::new());

/// Make the node whose data directory is `data_dir` give its shared HTTP client `timeout`,
/// so a test can show a transfer outlives it without waiting out the 30 s a cluster uses.
/// The client is built when the node starts: set it in `Cluster::start_with`'s `configure`.
pub fn shared_http_timeout(data_dir: &std::path::Path, timeout: Duration) {
    if let Ok(mut t) = SHARED_HTTP_TIMEOUT.lock() {
        t.retain(|(d, _)| d != data_dir);
        t.push((data_dir.to_owned(), timeout));
    }
}

/// The timeout [`shared_http_timeout`] set for the node whose data directory is `data_dir`.
pub(crate) fn shared_http_timeout_override(data_dir: &std::path::Path) -> Option<Duration> {
    SHARED_HTTP_TIMEOUT
        .lock()
        .ok()?
        .iter()
        .find(|(d, _)| d == data_dir)
        .map(|(_, t)| *t)
}

/// A value a test sets for the node whose data directory is `dir`.
pub(crate) struct PerNode<V>(Mutex<Vec<(std::path::PathBuf, V)>>);

impl<V> PerNode<V> {
    const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    pub(crate) fn set(&self, dir: impl AsRef<std::path::Path>, value: V) {
        let dir = dir.as_ref();
        if let Ok(mut t) = self.0.lock() {
            t.retain(|(d, _)| d != dir);
            t.push((dir.to_owned(), value));
        }
    }

    pub(crate) fn get(&self, dir: impl AsRef<std::path::Path>) -> Option<V>
    where
        V: Clone,
    {
        self.update(dir, |v| v.clone())
    }

    pub(crate) fn update<R>(
        &self,
        dir: impl AsRef<std::path::Path>,
        f: impl FnOnce(&mut V) -> R,
    ) -> Option<R> {
        let dir = dir.as_ref();
        let mut t = self.0.lock().ok()?;
        t.iter_mut().find(|(d, _)| d == dir).map(|(_, v)| f(v))
    }
}

/// The system state with its sessions that [`keep_sessions`] took, by cluster name.
static KEPT_SESSIONS: PerNode<crate::system::SystemState> = PerNode::new();

/// Have the cluster of `node`, founded again, hold on root the sessions `node` holds now, as
/// releases before 1.0.0-rc.50 founded one.
pub fn keep_sessions(node: &crate::Node) {
    KEPT_SESSIONS.set(&node.config.cluster, state_with_sessions(node));
}

/// Root's state with the sessions of every session group in it: what a recovery file held before
/// 1.0.0-rc.50.
#[must_use]
pub fn state_with_sessions(node: &crate::Node) -> crate::system::SystemState {
    let mut state = node.sys(Clone::clone);
    for g in node.hosted_sessions() {
        g.read_local(|m, _| crate::system::fold_sessions(&mut state, &m.state));
    }
    state
}

pub(crate) fn found_with_sessions(cluster: &str, state: &mut crate::system::SystemState) {
    if let Some(kept) = KEPT_SESSIONS.get(cluster) {
        state.sessions = kept.sessions;
        state.used_proofs = kept.used_proofs;
    }
}

/// The `(idle, deadline)` of the view streams of nodes that cut them sooner.
pub(crate) static VIEW_STREAM_LIMITS: PerNode<(Duration, Duration)> = PerNode::new();

/// Make the node whose data directory is `data_dir` drop a view stream whose reader takes no
/// bytes for `idle`, or that lasts longer than `deadline`. Set it in `Cluster::start_with`'s
/// `configure`.
pub fn view_stream_limits(data_dir: &std::path::Path, idle: Duration, deadline: Duration) {
    VIEW_STREAM_LIMITS.set(data_dir, (idle, deadline));
}

/// The connections of nodes that take fewer than their files allow.
pub(crate) static CONNECTION_SHARES: PerNode<crate::connections::Shares> = PerNode::new();

/// Make the node whose data directory is `data_dir` take as many connections as `shares` says.
/// Set it in `Cluster::start_with`'s `configure`.
pub fn connection_shares(data_dir: &std::path::Path, shares: crate::connections::Shares) {
    CONNECTION_SHARES.set(data_dir, shares);
}

/// The MiB of excess segment loads an app's streams may cost per minute.
pub(crate) static VIEW_STREAM_LOAD_BUDGET: PerNode<u64> = PerNode::new();

/// Make the node whose data directory is `data_dir` allow each app's view streams `mib` MiB a
/// minute of loads beyond the bytes they send (at least 64, the most one stream may cost). Set it
/// in `Cluster::start_with`'s `configure`.
pub fn view_stream_load_budget(data_dir: &std::path::Path, mib: u64) {
    VIEW_STREAM_LOAD_BUDGET.set(data_dir, mib);
}

/// The grace before a non-member's stream is cut without a confirmation of bytes egress.
pub(crate) static EGRESS_GRACE: PerNode<Duration> = PerNode::new();

/// Make the node whose data directory is `data_dir` cut a non-member's stream after `grace`
/// without a confirmation that bytes egress is on. Set it in `Cluster::start_with`'s `configure`.
pub fn egress_grace(data_dir: &std::path::Path, grace: Duration) {
    EGRESS_GRACE.set(data_dir, grace);
}

/// When each node last cut a stream for want of a confirmation of bytes egress.
static EGRESS_UNCONFIRMED_CUTS: PerNode<std::time::Instant> = PerNode::new();

/// Notes that the node whose data directory is `data_dir` just cut a stream past its grace.
pub(crate) fn note_egress_unconfirmed_cut(data_dir: &std::path::Path) {
    EGRESS_UNCONFIRMED_CUTS.set(data_dir, std::time::Instant::now());
}

/// When the node whose data directory is `data_dir` last cut a stream because bytes egress
/// could not be confirmed within its grace, as the node decided it: the client sees the cut
/// only once it has read the bytes already sent ahead of it.
pub fn egress_unconfirmed_cut_at(data_dir: &std::path::Path) -> Option<std::time::Instant> {
    EGRESS_UNCONFIRMED_CUTS.get(data_dir)
}

/// How many pieces each node let go on streams that ask about bytes egress, and when the last was.
static EGRESS_SENT: PerNode<(u64, std::time::Instant)> = PerNode::new();

/// Notes that the node whose data directory is `data_dir` just let a piece of such a stream go.
pub(crate) fn note_egress_sent(data_dir: &std::path::Path) {
    let sent = egress_sent(data_dir).map_or(0, |(n, _)| n);
    EGRESS_SENT.set(data_dir, (sent + 1, std::time::Instant::now()));
}

/// How many pieces the node whose data directory is `data_dir` let go on streams that ask about
/// bytes egress, and when the last was: one that waits for its reader lets none go.
pub fn egress_sent(data_dir: &std::path::Path) -> Option<(u64, std::time::Instant)> {
    EGRESS_SENT.get(data_dir)
}

/// The egress starts a caller may make on one app per minute.
pub(crate) static EGRESS_STARTS: PerNode<u32> = PerNode::new();

/// Make the node whose data directory is `data_dir` allow each caller `per_minute` starts of
/// bytes egress on an app. Set it in `Cluster::start_with`'s `configure`.
pub fn egress_starts_per_minute(data_dir: &std::path::Path, per_minute: u32) {
    EGRESS_STARTS.set(data_dir, per_minute);
}

/// Whether callers the app's grants reach count as inside for bytes egress.
pub(crate) static GRANTS_INSIDE: PerNode<bool> = PerNode::new();

/// Make the node whose data directory is `data_dir` judge a caller the grants reach as inside
/// (the default) or, with `false`, as outside like a link visitor, so the outside path can be
/// driven by a signed-in account.
pub fn grants_inside(data_dir: &std::path::Path, inside: bool) {
    GRANTS_INSIDE.set(data_dir, inside);
}

/// The egress log writes that fail next on a node, so a row that cannot be written is testable.
pub(crate) static EGRESS_LOG_FAILS: PerNode<u32> = PerNode::new();

/// Make the next `writes` egress log writes of the node whose data directory is `data_dir` fail,
/// as a log that cannot be reached does. Settable at any time.
pub fn fail_egress_log(data_dir: &std::path::Path, writes: u32) {
    EGRESS_LOG_FAILS.set(data_dir, writes);
}

/// Per node: the shape its `internal/call` answers take, `0` this release's, `1` the previous
/// release's (`opened` only when the run opened a file), `2` that with `opened` always present.
pub(crate) static ANSWER_SHAPE: PerNode<u8> = PerNode::new();

/// Make the node whose data directory is `data_dir` answer a peer's `internal/call` as a leader
/// of the previous release does (`shape` 1, or 2 for an `opened` that is always present).
pub fn previous_release_answers(data_dir: &std::path::Path, shape: u8) {
    ANSWER_SHAPE.set(data_dir, shape);
}

pub(crate) fn answer_shaped(data_dir: &std::path::Path, answer: &mut serde_json::Value) {
    let shape = ANSWER_SHAPE.get(data_dir).unwrap_or(0);
    let Some(map) = answer.as_object_mut().filter(|_| shape > 0) else {
        return;
    };
    for key in ["openedFrom", "rowLogged", "egressJudged"] {
        let _gone = map.remove(key);
    }
    if shape == 2 {
        let _kept = map.entry("opened").or_insert_with(|| serde_json::json!([]));
    }
}

/// Per node: whether call answers wait before their post-commit egress check, and how many wait.
pub(crate) static CALL_ANSWERS: PerNode<(bool, u32)> = PerNode::new();

/// Make the node whose data directory is `data_dir` hold every call answer just before its
/// post-commit egress check, until `hold` is `false`.
pub fn hold_call_answers(data_dir: &std::path::Path, hold: bool) {
    CALL_ANSWERS.set(data_dir, (hold, 0));
}

/// How many call answers of the node wait under [`hold_call_answers`].
pub fn parked_call_answers(data_dir: &std::path::Path) -> u32 {
    CALL_ANSWERS.get(data_dir).map_or(0, |(_, n)| n)
}

pub(crate) async fn park_call_answer(data_dir: &std::path::Path) {
    park(&CALL_ANSWERS, data_dir).await;
}

/// Per step of [`hold_org_moves`] and node: whether moves to another organization wait there, and
/// how many do.
static ORG_MOVES: [PerNode<(bool, u32)>; 3] = [const { PerNode::new() }; 3];

/// Make the node whose data directory is `data_dir` hold every move of an app to another
/// organization at `step` (0: the app's record read and nothing written, 1: the target judged the
/// move, 2: the source let the app go), until `hold` is `false`.
pub fn hold_org_moves(data_dir: &std::path::Path, step: usize, hold: bool) {
    ORG_MOVES[step].set(data_dir, (hold, 0));
}

/// How many moves of the node wait at `step` under [`hold_org_moves`].
pub fn parked_org_moves(data_dir: &std::path::Path, step: usize) -> u32 {
    ORG_MOVES[step].get(data_dir).map_or(0, |(_, n)| n)
}

pub(crate) async fn park_org_move(data_dir: &std::path::Path, step: usize) {
    park(&ORG_MOVES[step], data_dir).await;
}

/// The nodes that move an app as an earlier release does ([`move_at_once`]).
static MOVES_AT_ONCE: PerNode<bool> = PerNode::new();

/// Have the node whose data directory is `data_dir` move apps to another organization as a node of
/// an earlier release does, while the cluster version is below `Feature::WaitingMoves`.
pub fn move_at_once(data_dir: &std::path::Path) {
    MOVES_AT_ONCE.set(data_dir, true);
}

pub(crate) fn moves_at_once(data_dir: &std::path::Path) -> bool {
    MOVES_AT_ONCE.get(data_dir) == Some(true)
}

/// How long a node's organizations let a move wait for its request ([`end_org_moves_after`]).
pub(crate) static END_MOVES_AFTER: PerNode<Duration> = PerNode::new();

/// End the moves waiting in the organizations the node leads `after` it first saw them.
pub fn end_org_moves_after(data_dir: &std::path::Path, after: Duration) {
    END_MOVES_AFTER.set(data_dir, after);
}

/// Per node and tenant, whether its mirrors to root wait and how many do ([`hold_confirmed_mirrors`]).
static CONFIRMED_MIRRORS: PerNode<(bool, u32)> = PerNode::new();

/// Make the node whose data directory is `data_dir` hold every mirror of `org` to root once its
/// copy of the tenant is confirmed, until `hold` is `false`.
pub fn hold_confirmed_mirrors(data_dir: &std::path::Path, org: &str, hold: bool) {
    CONFIRMED_MIRRORS.set(data_dir.join(org), (hold, 0));
}

/// How many mirrors of `org` wait on the node under [`hold_confirmed_mirrors`].
pub fn parked_mirrors(data_dir: &std::path::Path, org: &str) -> u32 {
    CONFIRMED_MIRRORS
        .get(data_dir.join(org))
        .map_or(0, |(_, n)| n)
}

pub(crate) async fn park_mirror(data_dir: &std::path::Path, org: &str) {
    park(&CONFIRMED_MIRRORS, &data_dir.join(org)).await;
}

/// Per node: whether its checks of calling nodes wait once the attestation is judged, and how many.
static CALLER_CHECKS: PerNode<(bool, u32)> = PerNode::new();

/// Make the node whose data directory is `data_dir` hold every check of a calling node, the
/// attestation judged and nothing remembered, until `hold` is `false`.
pub fn hold_caller_checks(data_dir: &std::path::Path, hold: bool) {
    CALLER_CHECKS.set(data_dir, (hold, 0));
}

/// How many checks of the node wait under [`hold_caller_checks`].
pub fn parked_caller_checks(data_dir: &std::path::Path) -> u32 {
    CALLER_CHECKS.get(data_dir).map_or(0, |(_, n)| n)
}

pub(crate) async fn park_caller_check(data_dir: &std::path::Path) {
    park(&CALLER_CHECKS, data_dir).await;
}

/// Per node: whether calls of other nodes wait once their check ended, and how many.
static CHECKED_CALLERS: PerNode<(bool, u32)> = PerNode::new();

/// Make the node whose data directory is `data_dir` hold every call of a node it just checked, not
/// yet looked at once more, until `hold` is `false`.
pub fn hold_checked_callers(data_dir: &std::path::Path, hold: bool) {
    CHECKED_CALLERS.set(data_dir, (hold, 0));
}

/// How many calls to the node wait under [`hold_checked_callers`].
pub fn parked_checked_callers(data_dir: &std::path::Path) -> u32 {
    CHECKED_CALLERS.get(data_dir).map_or(0, |(_, n)| n)
}

pub(crate) async fn park_checked_caller(data_dir: &std::path::Path) {
    park(&CHECKED_CALLERS, data_dir).await;
}

async fn park(held: &PerNode<(bool, u32)>, data_dir: &std::path::Path) {
    if held.update(data_dir, |(hold, n)| {
        *n += u32::from(*hold);
        *hold
    }) != Some(true)
    {
        return;
    }
    while held.get(data_dir).is_some_and(|(hold, _)| hold) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let _left = held.update(data_dir, |(_, n)| *n = n.saturating_sub(1));
}

/// Per node: whether it refuses to name the members of the app groups it leads, and how often it
/// was asked.
static MEMBER_ASKS: PerNode<(bool, u32)> = PerNode::new();

/// Make the node whose data directory is `data_dir` refuse `internal/app-members`, as one of a
/// release without it does, until `refuse` is `false`.
pub fn refuse_member_asks(data_dir: &std::path::Path, refuse: bool) {
    MEMBER_ASKS.set(data_dir, (refuse, 0));
}

/// How often the node was asked since [`refuse_member_asks`].
pub fn member_asks(data_dir: &std::path::Path) -> u32 {
    MEMBER_ASKS.get(data_dir).map_or(0, |(_, n)| n)
}

pub(crate) fn member_ask_refused(data_dir: &std::path::Path) -> bool {
    let asked = MEMBER_ASKS.update(data_dir, |(refuse, n)| {
        *n += 1;
        *refuse
    });
    asked.unwrap_or(false)
}

/// Per node: whether a visitor's held body waits before the leader judges it, and how many wait.
pub(crate) static VISITOR_BODIES: PerNode<(bool, u32)> = PerNode::new();

/// Make the node whose data directory is `data_dir` hold every visitor's body it runs a call
/// with just before it judges the body again (`visitor_body_refusal`), after the gate stored it,
/// until `hold` is `false`, so a test can change the link in between.
pub fn hold_visitor_bodies(data_dir: &std::path::Path, hold: bool) {
    VISITOR_BODIES.set(data_dir, (hold, 0));
}

/// How many visitors' bodies of the node wait under [`hold_visitor_bodies`].
pub fn parked_visitor_bodies(data_dir: &std::path::Path) -> u32 {
    VISITOR_BODIES.get(data_dir).map_or(0, |(_, n)| n)
}

pub(crate) async fn park_visitor_body(data_dir: &std::path::Path) {
    if VISITOR_BODIES.update(data_dir, |(hold, n)| {
        *n += u32::from(*hold);
        *hold
    }) != Some(true)
    {
        return;
    }
    while VISITOR_BODIES.get(data_dir).is_some_and(|(hold, _)| hold) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let _left = VISITOR_BODIES.update(data_dir, |(_, n)| *n = n.saturating_sub(1));
}

/// Nodes whose `GET /internal/segment/{hash}` answers late, by public URL.
static SLOW_SEGMENT_READS: Mutex<Vec<(String, Duration)>> = Mutex::new(Vec::new());

/// Make the node at `public_url` answer a peer's read of a segment only after `delay`, as a
/// peer on a slow link does, so a test sees what waits on a replica's segments.
pub fn slow_segment_reads(public_url: &str, delay: Duration) {
    if let Ok(mut s) = SLOW_SEGMENT_READS.lock() {
        s.retain(|(u, _)| u != public_url);
        s.push((public_url.to_owned(), delay));
    }
}

/// How long a node waits for another one to serve a segment that a restore or an undo needs.
pub(crate) static SEGMENT_WAIT: PerNode<Duration> = PerNode::new();

/// Make the node whose data directory is `data_dir` wait `wait` for such a segment.
pub fn segment_wait(data_dir: &std::path::Path, wait: Duration) {
    SEGMENT_WAIT.set(data_dir, wait);
}

/// Nodes that keep no segment they fetch.
pub(crate) static SEGMENTS_NOT_KEPT: PerNode<bool> = PerNode::new();

/// Held to read while a node stores a segment it was given.
static KEEPING_SEGMENT: std::sync::RwLock<()> = std::sync::RwLock::new(());

pub(crate) fn keeping_segment() -> std::sync::RwLockReadGuard<'static, ()> {
    KEEPING_SEGMENT
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Make the node whose data directory is `data_dir` fail to store a segment, as on a full disk.
/// A store under way has ended once this returns.
pub fn keep_no_segments(data_dir: &std::path::Path, on: bool) {
    SEGMENTS_NOT_KEPT.set(data_dir, on);
    drop(KEEPING_SEGMENT.write());
}

/// How long what a check of a restore point's files found is known, by node.
pub(crate) static CHECKED_HOLD: PerNode<Duration> = PerNode::new();

/// Make the node whose data directory is `data_dir` know for `hold` what such a check found.
pub fn checked_hold(data_dir: &std::path::Path, hold: Duration) {
    CHECKED_HOLD.set(data_dir, hold);
}

/// How long an undo's check may take for all the files, by node.
pub(crate) static FILES_WAIT: PerNode<Duration> = PerNode::new();

/// Make the node whose data directory is `data_dir` end an undo's check of the files after `wait`.
pub fn files_wait(data_dir: &std::path::Path, wait: Duration) {
    FILES_WAIT.set(data_dir, wait);
}

/// How long a node's own read of a segment takes at least.
pub(crate) static DISK_WAIT: PerNode<Duration> = PerNode::new();

/// Make the node whose data directory is `data_dir` read each segment it has for `wait`, as from a
/// slow disk: the thread that reads does nothing else meanwhile.
pub fn slow_disk(data_dir: &std::path::Path, wait: Duration) {
    DISK_WAIT.set(data_dir, wait);
}

/// The delay [`slow_segment_reads`] set for the node at `public_url`.
pub(crate) fn segment_read_delay(public_url: &str) -> Option<Duration> {
    SLOW_SEGMENT_READS
        .lock()
        .ok()?
        .iter()
        .find(|(u, _)| u == public_url)
        .map(|(_, d)| *d)
}

/// How long the segments of an app without a backup stay in a backup directory, by node.
pub(crate) static ORPHANED_AFTER: PerNode<Duration> = PerNode::new();

/// Make the node whose data directory is `data_dir` delete the segments in its backup directory of
/// an app without a backup there `after` the directory last changed, not a day.
pub fn orphaned_after(data_dir: &std::path::Path, after: Duration) {
    ORPHANED_AFTER.set(data_dir, after);
}

/// Per node: how much more time passed for its clean-up of uploaded packs and full copies, and by how
/// many seconds its wall clock was set besides.
static CLEAN_UP_CLOCKS: PerNode<(Duration, i64)> = PerNode::new();
/// Per node: when [`clean_up_ahead`] was last called, Unix seconds.
static CLEAN_UPS_AHEAD: PerNode<u64> = PerNode::new();

/// Make the node whose data directory is `data_dir` clean its uploaded packs and full copies up as if
/// `more` time had passed. What comes into its backup directory from this second on comes after that.
pub fn clean_up_ahead(data_dir: &std::path::Path, more: Duration) {
    let (ahead, set_by) = clean_up_clock_of(data_dir);
    CLEAN_UP_CLOCKS.set(data_dir, (ahead + more, set_by));
    CLEAN_UPS_AHEAD.set(data_dir, crate::types::now_secs());
}

/// When a file that came into the node's backup directory `at` came for its clean-up.
pub(crate) fn clean_up_arrival(data_dir: &std::path::Path, at: u64) -> u64 {
    let is_before = CLEAN_UPS_AHEAD.get(data_dir).is_none_or(|since| at < since);
    let (ahead, set_by) = clean_up_clock_of(data_dir);
    if is_before {
        at
    } else {
        (at + ahead.as_secs()).saturating_add_signed(set_by)
    }
}

/// Set the wall clock that clean-up goes by `by` seconds ahead, or back.
pub fn set_clean_up_clock(data_dir: &std::path::Path, by: i64) {
    CLEAN_UP_CLOCKS.set(data_dir, (clean_up_clock_of(data_dir).0, by));
}

pub(crate) fn clean_up_clock_of(data_dir: &std::path::Path) -> (Duration, i64) {
    CLEAN_UP_CLOCKS.get(data_dir).unwrap_or_default()
}

/// Per node: how long its builds have run when they begin.
static BUILDS_BEGUN: PerNode<Duration> = PerNode::new();

/// Make each build of a state on the node whose data directory is `data_dir` begin as if it had run
/// for `ago`.
pub fn builds_begun(data_dir: &std::path::Path, ago: Duration) {
    BUILDS_BEGUN.set(data_dir, ago);
}

pub(crate) fn build_until(
    data_dir: &std::path::Path,
    until: std::time::Instant,
) -> std::time::Instant {
    until - BUILDS_BEGUN.get(data_dir).unwrap_or_default()
}

/// Per step of [`hold_clean_ups`] and node: whether its clean-ups wait there, and how many do.
static CLEAN_UPS: [PerNode<(bool, u32)>; 2] = [const { PerNode::new() }; 2];

/// Make the node whose data directory is `data_dir` hold every clean-up that found something to
/// delete at `step` (0: before it judges that again, 1: after, and before it deletes any), until
/// `hold` is `false`.
pub fn hold_clean_ups(data_dir: &std::path::Path, step: usize, hold: bool) {
    CLEAN_UPS[step].set(data_dir, (hold, 0));
}

/// How many clean-ups of the node wait at `step` under [`hold_clean_ups`].
pub fn parked_clean_ups(data_dir: &std::path::Path, step: usize) -> u32 {
    CLEAN_UPS[step].get(data_dir).map_or(0, |(_, n)| n)
}

pub(crate) async fn park_clean_up(data_dir: &std::path::Path, step: usize) {
    park(&CLEAN_UPS[step], data_dir).await;
}

/// How long a stopped restore waits before its group's leader takes it up again, by node.
pub(crate) static RESTORE_RESUME: PerNode<Duration> = PerNode::new();

/// Make the node whose data directory is `data_dir` take a stopped restore up again after
/// `after` instead of `node::restore::RESUME_AFTER`, so a test sees it without waiting that out.
pub fn restore_resume_after(data_dir: &std::path::Path, after: Duration) {
    RESTORE_RESUME.set(data_dir, after);
}

/// How long groups that go wait for their last pack, by node.
pub(crate) static LAST_PIECES: PerNode<Duration> = PerNode::new();

/// Have the node of `data_dir` write the last pack of the groups it drops within `within`, so that a
/// test need not wait out `node::pieces::LAST_PIECE_WITHIN`.
pub fn last_pieces_within(data_dir: &std::path::Path, within: Duration) {
    LAST_PIECES.set(data_dir, within);
}

/// How long a founder waits before each write of an organization's restore, by node.
pub(crate) static TENANT_RESTORE: PerNode<Duration> = PerNode::new();

/// Make the founder on `data_dir` wait `pause` before each write of an organization's restore, so
/// that a small restore takes as long as a large one.
pub fn slow_tenant_restore(data_dir: &std::path::Path, pause: Duration) {
    TENANT_RESTORE.set(data_dir, pause);
}

/// How often an unchanged organization is backed up again, by node.
pub(crate) static ORGANIZATION_BACKUP_EVERY: PerNode<Duration> = PerNode::new();

/// Make the node on `data_dir` back an unchanged organization up again after `every`.
pub fn back_organizations_up_every(data_dir: &std::path::Path, every: Duration) {
    ORGANIZATION_BACKUP_EVERY.set(data_dir, every);
}

/// Which nodes back organizations up whole, as releases before did.
pub(crate) static WHOLE_ORGANIZATIONS: PerNode<bool> = PerNode::new();

/// Make the node on `data_dir` back organizations up whole, as an earlier release does.
pub fn back_organizations_up_whole(data_dir: &std::path::Path, whole: bool) {
    WHOLE_ORGANIZATIONS.set(data_dir, whole);
}

/// How long a leader of founding nodes none of which founds the cluster waits to say so, by node.
pub(crate) static UNFOUNDED: PerNode<Duration> = PerNode::new();

/// Make the node on `data_dir` warn after `wait` instead of `node::UNFOUNDED_WAIT` that none of
/// the founding nodes founds the cluster.
pub fn unfounded_warning_after(data_dir: &std::path::Path, wait: Duration) {
    UNFOUNDED.set(data_dir, wait);
}

/// The last warning a node gave that its cluster is not founded yet, by node.
pub(crate) static FOUNDING_WARNING: PerNode<String> = PerNode::new();

/// The last warning the node on `data_dir` gave that its cluster is not founded yet.
pub fn founding_warning(data_dir: &std::path::Path) -> Option<String> {
    FOUNDING_WARNING.get(data_dir)
}

/// How long a node waits for a snapshot to take a restore point of, by node.
pub(crate) static RESTORE_POINT_WAIT: PerNode<Duration> = PerNode::new();

/// Make the node whose data directory is `data_dir` give up on a restore point after `wait`
/// instead of what `node::RESTORE_POINT_WAIT` leaves it. Zero ends the waits under way too.
pub fn restore_point_wait(data_dir: &std::path::Path, wait: Duration) {
    RESTORE_POINT_WAIT.set(data_dir, wait);
}

/// Returns once [`restore_point_wait`] set the node's wait to zero.
pub(crate) async fn restore_point_given_up(data_dir: &std::path::Path) {
    while RESTORE_POINT_WAIT.get(data_dir) != Some(Duration::ZERO) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// How long a restore point somebody waits for may take, by node.
pub(crate) static SHORT_RESTORE_POINT_WAIT: PerNode<Duration> = PerNode::new();

/// Make the node whose data directory is `data_dir` wait `wait` where it would wait
/// `node::RESTORE_POINT_WAIT` or less; an update on its own keeps its longer wait.
pub fn short_restore_point_wait(data_dir: &std::path::Path, wait: Duration) {
    SHORT_RESTORE_POINT_WAIT.set(data_dir, wait);
}

/// How long a pass waits for an update before it goes on beside it, by node.
pub(crate) static AUTO_UPDATE_TURN: PerNode<Duration> = PerNode::new();

/// Make a pass on the node whose data directory is `data_dir` wait `turn` for each update.
pub fn auto_update_turn(data_dir: &std::path::Path, turn: Duration) {
    AUTO_UPDATE_TURN.set(data_dir, turn);
}

/// How long an undo or a restore waits for the present secrets of its app, by node.
pub(crate) static SECRETS_WAIT: PerNode<Duration> = PerNode::new();

/// Make the node whose data directory is `data_dir` wait `wait` for the present secrets of an app
/// instead of `ASK_WAIT` in `node/present_secrets.rs`.
pub fn secrets_wait(data_dir: &std::path::Path, wait: Duration) {
    SECRETS_WAIT.set(data_dir, wait);
}

/// How long an upgrade waits for the record of the one that switched its app, by node.
pub(crate) static RECORD_WAIT: PerNode<Duration> = PerNode::new();

/// Make an upgrade on the node whose data directory is `data_dir` that finds its app switched
/// already wait `wait` for that record instead of `RECORD_WAIT` in `api/upgrades.rs`.
pub fn record_wait(data_dir: &std::path::Path, wait: Duration) {
    RECORD_WAIT.set(data_dir, wait);
}

/// Nodes that hold a secret's change once it is committed, and whether one waits.
static HELD_SECRET_CHANGES: PerNode<(bool, bool)> = PerNode::new();

/// Make the node whose data directory is `data_dir` answer no change of an app's secret, committed
/// there as its leader, while `hold`.
pub fn hold_secret_changes(data_dir: &std::path::Path, hold: bool) {
    HELD_SECRET_CHANGES.set(data_dir, (hold, false));
}

/// Whether a change waits for [`hold_secret_changes`].
#[must_use]
pub fn secret_change_waits(data_dir: &std::path::Path) -> bool {
    HELD_SECRET_CHANGES.get(data_dir) == Some((true, true))
}

pub(crate) async fn secret_change_held(data_dir: &std::path::Path) {
    let held = |h: &mut (bool, bool)| {
        h.1 = h.0;
        h.0
    };
    while HELD_SECRET_CHANGES.update(data_dir, held) == Some(true) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Nodes that read no app's present secret values, and those that hold a restore before its seed.
static SILENT_SECRETS: PerNode<bool> = PerNode::new();
static HELD_SEEDS: PerNode<bool> = PerNode::new();
static SEEDS_REACHED: PerNode<usize> = PerNode::new();
static CUT_SEED_ENDS: PerNode<bool> = PerNode::new();

/// Make the node whose data directory is `data_dir` answer no app's present secret values, as one
/// whose group confirms none, until `silent` is `false`.
pub fn silence_secrets(data_dir: &std::path::Path, silent: bool) {
    SILENT_SECRETS.set(data_dir, silent);
}

pub(crate) fn secrets_silent(data_dir: &std::path::Path) -> bool {
    SILENT_SECRETS.get(data_dir) == Some(true)
}

static HELD_SECRETS: PerNode<(bool, bool)> = PerNode::new();

/// Make the node whose data directory is `data_dir` answer nothing yet of the secret values of a
/// group its app left, until `hold` is `false`.
pub fn hold_left_secrets(data_dir: &std::path::Path, hold: bool) {
    HELD_SECRETS.set(data_dir, (hold, false));
}

/// Whether a read waits where [`hold_left_secrets`] holds it.
pub fn left_secrets_wait(data_dir: &std::path::Path) -> bool {
    HELD_SECRETS.get(data_dir) == Some((true, true))
}

pub(crate) async fn left_secrets_held(data_dir: &std::path::Path) {
    while HELD_SECRETS.get(data_dir).is_some_and(|(hold, _)| hold) {
        HELD_SECRETS.set(data_dir, (true, true));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

static NOT_HELD_SECRETS: PerNode<bool> = PerNode::new();

/// Make the node whose data directory is `data_dir` keep no secret values for the restores and
/// undos it seeds, while `on`.
pub fn hold_no_secrets(data_dir: &std::path::Path, on: bool) {
    NOT_HELD_SECRETS.set(data_dir, on);
}

pub(crate) fn secrets_not_held(data_dir: &std::path::Path) -> bool {
    NOT_HELD_SECRETS.get(data_dir) == Some(true)
}

/// Make the node whose data directory is `data_dir` hold a restore it logged before it seeds the
/// new group, until `hold` is `false`.
pub fn hold_seeds(data_dir: &std::path::Path, hold: bool) {
    HELD_SEEDS.set(data_dir, hold);
}

/// How many tries to fill a restored group on the node whose data directory is `data_dir` got to
/// where [`hold_seeds`] holds them.
pub fn seeds_reached(data_dir: &std::path::Path) -> usize {
    SEEDS_REACHED.get(data_dir).unwrap_or_default()
}

/// Make the node whose data directory is `data_dir` stop the next restore it seeds once the new
/// group is filled, before the restore ends.
pub fn cut_next_seed_end(data_dir: &std::path::Path) {
    CUT_SEED_ENDS.set(data_dir, true);
}

pub(crate) fn seed_end_cut(data_dir: &std::path::Path) -> bool {
    CUT_SEED_ENDS.update(data_dir, std::mem::take) == Some(true)
}

pub(crate) async fn seed_held(data_dir: &std::path::Path) {
    SEEDS_REACHED.set(data_dir, seeds_reached(data_dir) + 1);
    while HELD_SEEDS.get(data_dir) == Some(true) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The most updates that apply on their own a node runs at once, where a test set it.
pub(crate) static MOST_AUTO_UPDATES: PerNode<usize> = PerNode::new();

/// Make the node whose data directory is `data_dir` run at most `most` updates that apply on
/// their own at once instead of `node::MAX_AUTO_UPDATES_PER_PASS`.
pub fn most_auto_updates(data_dir: &std::path::Path, most: usize) {
    MOST_AUTO_UPDATES.set(data_dir, most);
}

/// Nodes that answer a peer's request for a restore point with their state before the first entry.
static STARTING_RESTORE_POINTS: PerNode<bool> = PerNode::new();

/// Make the node whose data directory is `data_dir` answer a peer that asks it for a restore point
/// with index 0, as a replica that has no snapshot yet may.
pub fn answer_starting_restore_points(data_dir: &std::path::Path) {
    STARTING_RESTORE_POINTS.set(data_dir, true);
}

pub(crate) fn starting_restore_point(data_dir: &std::path::Path) -> bool {
    STARTING_RESTORE_POINTS.get(data_dir) == Some(true)
}

/// Nodes that answer a peer's request for a restore point with one of another group.
static OTHER_GROUPS_RESTORE_POINTS: PerNode<bool> = PerNode::new();

/// Make the node whose data directory is `data_dir` answer a peer that asks it for a restore point
/// with one of a group the app is not in, as a replica behind on the directory may.
pub fn answer_other_groups_restore_points(data_dir: &std::path::Path) {
    OTHER_GROUPS_RESTORE_POINTS.set(data_dir, true);
}

pub(crate) fn other_groups_restore_point(data_dir: &std::path::Path) -> bool {
    OTHER_GROUPS_RESTORE_POINTS.get(data_dir) == Some(true)
}

/// What an undo is about to do: judge its caller, keep the newest states, write its record, answer that
/// it is written (on the organization's leader), or seed its groups. A restore writes and seeds too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoStep {
    Judge,
    Keep,
    Write,
    Answer,
    Seed,
}

/// Nodes that hold an undo before a step, and whether one waits.
static HELD_UNDOS: PerNode<(Option<UndoStep>, bool)> = PerNode::new();

/// Make the node whose data directory is `data_dir` hold each undo before `step`, until `None`.
pub fn hold_undos(data_dir: &std::path::Path, step: Option<UndoStep>) {
    HELD_UNDOS.set(data_dir, (step, false));
}

/// Whether an undo waits for [`hold_undos`] on the node whose data directory is `data_dir`.
#[must_use]
pub fn undo_waits(data_dir: &std::path::Path) -> bool {
    HELD_UNDOS.get(data_dir).is_some_and(|(_, waits)| waits)
}

pub(crate) async fn undo_held(data_dir: &std::path::Path, step: UndoStep) {
    let held = |h: &mut (Option<UndoStep>, bool)| {
        let here = h.0 == Some(step);
        h.1 |= here;
        here
    };
    while HELD_UNDOS.update(data_dir, held) == Some(true) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// What a test runs in a node's segment sweep, before each deletion it has decided on.
pub(crate) static BEFORE_SEGMENT_DELETION: PerNode<std::sync::Arc<dyn Fn() + Send + Sync>> =
    PerNode::new();

/// Make the node whose data directory is `data_dir` run `then` in its segment sweep between
/// finding a segment unpinned and deleting it, so a test pins it meanwhile.
pub fn before_segment_deletion(
    data_dir: &std::path::Path,
    then: std::sync::Arc<dyn Fn() + Send + Sync>,
) {
    BEFORE_SEGMENT_DELETION.set(data_dir, then);
}

/// Nodes that hold the record of an upgrade its app's group already ran.
static HELD_UPGRADE_RECORDS: PerNode<bool> = PerNode::new();

/// Make the node whose data directory is `data_dir` hold each `UpgradeApp` it would write once
/// the app's group switched, while `hold`, so a test runs another upgrade in between.
pub fn hold_upgrade_records(data_dir: &std::path::Path, hold: bool) {
    HELD_UPGRADE_RECORDS.set(data_dir, hold);
}

pub(crate) async fn upgrade_record_held(data_dir: &std::path::Path) {
    while HELD_UPGRADE_RECORDS.get(data_dir) == Some(true) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Nodes that hold an upgrade before it is judged first, and whether one waits.
static HELD_UPGRADES: PerNode<(bool, bool)> = PerNode::new();

/// Make the node whose data directory is `data_dir` hold each upgrade of an app its route let
/// through before it is judged again, while `hold`, so a test runs another one in between.
pub fn hold_upgrades(data_dir: &std::path::Path, hold: bool) {
    HELD_UPGRADES.set(data_dir, (hold, false));
}

/// Whether an upgrade waits for [`hold_upgrades`] on the node whose data directory is `data_dir`.
#[must_use]
pub fn upgrade_waits(data_dir: &std::path::Path) -> bool {
    HELD_UPGRADES.get(data_dir) == Some((true, true))
}

pub(crate) async fn upgrade_held(data_dir: &std::path::Path) {
    let held = |h: &mut (bool, bool)| {
        h.1 = h.0;
        h.0
    };
    while HELD_UPGRADES.update(data_dir, held) == Some(true) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The time nodes give a whole-app export to find its files' segments.
pub(crate) static EXPORT_PROBE: PerNode<Duration> = PerNode::new();

/// Make the node whose data directory is `data_dir` stop looking for an export's files after
/// `deadline`, so a test shows what a slow replica costs without waiting out the real one.
pub fn export_probe_deadline(data_dir: &std::path::Path, deadline: Duration) {
    EXPORT_PROBE.set(data_dir, deadline);
}

/// The `(files, state bytes, time)` a whole-app export of nodes that allow less is built within.
pub(crate) static EXPORT_BUILD: PerNode<(usize, u64, Duration)> = PerNode::new();

/// Make the node whose data directory is `data_dir` refuse a whole-app export of more than
/// `files` files or `state_bytes` bytes of state, or that takes `time` to build. Set it in
/// `Cluster::start_with`'s `configure`.
pub fn export_build_limits(
    data_dir: &std::path::Path,
    files: usize,
    state_bytes: u64,
    time: Duration,
) {
    EXPORT_BUILD.set(data_dir, (files, state_bytes, time));
}

/// The `(blobs, backlog)` limits of nodes that take refs from an xcall sooner, by data directory.
static RECEIVED_LIMITS: Mutex<Vec<(std::path::PathBuf, (usize, usize))>> = Mutex::new(Vec::new());

/// Make the node whose data directory is `data_dir` refuse a delivered ref past `blobs` blobs
/// held in all, or `backlog` unreferenced from one sending app. Set it in
/// `Cluster::start_with`'s `configure`.
pub fn received_limits(data_dir: &std::path::Path, blobs: usize, backlog: usize) {
    if let Ok(mut t) = RECEIVED_LIMITS.lock() {
        t.retain(|(d, _)| d != data_dir);
        t.push((data_dir.to_owned(), (blobs, backlog)));
    }
}

/// The limits [`received_limits`] set for the node whose data directory is `data_dir`.
pub(crate) fn received_limits_override(data_dir: &std::path::Path) -> Option<(usize, usize)> {
    RECEIVED_LIMITS
        .lock()
        .ok()?
        .iter()
        .find(|(d, _)| d == data_dir)
        .map(|(_, l)| *l)
}

/// Data directories whose node pauses xcall deliveries, and those whose app code sees no file.
static PAUSED_XCALLS: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());
static HIDDEN_FILES: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

fn toggle(list: &Mutex<Vec<std::path::PathBuf>>, at: impl AsRef<std::path::Path>, on: bool) {
    if let Ok(mut l) = list.lock() {
        l.retain(|d| d != at.as_ref());
        if on {
            l.push(at.as_ref().to_owned());
        }
    }
}

fn is_on(list: &Mutex<Vec<std::path::PathBuf>>, at: impl AsRef<std::path::Path>) -> bool {
    list.lock()
        .is_ok_and(|l| l.iter().any(|d| d == at.as_ref()))
}

/// Data directories whose node answers from an empty copy of an app as an earlier release does.
static EARLIER_EMPTY_COPIES: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Make the node whose data directory is `data_dir` answer what a peer passes on to its empty
/// copy of an app as an earlier release does: as an app of the removed engine.
pub fn earlier_empty_copies(data_dir: &std::path::Path, on: bool) {
    toggle(&EARLIER_EMPTY_COPIES, data_dir, on);
}

pub(crate) fn empty_copies_answer_as_earlier(data_dir: &std::path::Path) -> bool {
    is_on(&EARLIER_EMPTY_COPIES, data_dir)
}

/// Data directories whose node keeps the app groups it is no longer meant to hold.
static KEPT_APP_GROUPS: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());
static HELD_COPIES: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Make the node whose data directory is `data_dir` keep every app group it holds when it
/// is no longer meant to (`Node::reconcile` drops none), as it does until its next reconcile
/// pass: a group a restore moved its app out of stays beside the app's new group.
pub fn keep_app_groups(data_dir: &std::path::Path, on: bool) {
    toggle(&KEPT_APP_GROUPS, data_dir, on);
}

pub(crate) fn app_groups_kept(data_dir: &std::path::Path) -> bool {
    is_on(&KEPT_APP_GROUPS, data_dir)
}

/// Data directories whose node confirms to nobody that it leads an app group.
static UNCONFIRMED: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Make the node whose data directory is `data_dir` answer nothing about the app groups it
/// leads, itself neither, as one whose majority confirms it too late.
pub fn confirm_no_group(data_dir: &std::path::Path, on: bool) {
    toggle(&UNCONFIRMED, data_dir, on);
}

pub(crate) fn unconfirmed(data_dir: &std::path::Path) -> bool {
    is_on(&UNCONFIRMED, data_dir)
}

/// Have the node whose data directory is `data_dir` write full copies only when the test asks.
pub fn hold_copies(data_dir: &std::path::Path, on: bool) {
    toggle(&HELD_COPIES, data_dir, on);
}

pub(crate) fn copies_held(data_dir: &std::path::Path) -> bool {
    is_on(&HELD_COPIES, data_dir)
}

/// Make the node whose data directory is `data_dir` leave queued xcalls undelivered.
pub fn pause_xcalls(data_dir: &std::path::Path, on: bool) {
    toggle(&PAUSED_XCALLS, data_dir, on);
}

pub(crate) fn xcalls_paused(data_dir: &std::path::Path) -> bool {
    is_on(&PAUSED_XCALLS, data_dir)
}

/// Make the app code of the node whose data directory is `data_dir` see no file it holds, as it
/// sees none held inside a pipeline run: a file it writes again is new.
pub fn hide_files(data_dir: &std::path::Path, on: bool) {
    toggle(&HIDDEN_FILES, data_dir, on);
}

pub(crate) fn files_hidden(data_dir: &std::path::Path) -> bool {
    is_on(&HIDDEN_FILES, data_dir)
}

/// Data directories whose node cannot write its row of differences between replicas.
static UNWRITTEN_DIFFERENCES: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Have each write of the differences between replicas fail on the node whose data directory is
/// `data_dir`, or not.
pub fn fail_differences(data_dir: &std::path::Path, on: bool) {
    toggle(&UNWRITTEN_DIFFERENCES, data_dir, on);
}

/// Data directories of nodes that refuse to tell their digests.
static UNTOLD_DIGESTS: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Have the node at `data_dir` refuse at once each time another asks for its digests, or not.
pub fn refuse_digests(data_dir: &std::path::Path, on: bool) {
    toggle(&UNTOLD_DIGESTS, data_dir, on);
}

pub(crate) fn digests_refused(data_dir: &std::path::Path) -> bool {
    is_on(&UNTOLD_DIGESTS, data_dir)
}

/// Data directories of nodes that ask no other replica about a difference they found.
static UNWIDENED_DIFFERENCES: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Have the node at `data_dir` get no answer when it asks the other replicas about a difference.
pub fn answer_no_difference(data_dir: &std::path::Path, on: bool) {
    toggle(&UNWIDENED_DIFFERENCES, data_dir, on);
}

pub(crate) fn differences_unanswered(data_dir: &std::path::Path) -> bool {
    is_on(&UNWIDENED_DIFFERENCES, data_dir)
}

pub(crate) fn differences_fail(data_dir: &std::path::Path) -> bool {
    is_on(&UNWRITTEN_DIFFERENCES, data_dir)
}

/// Backup directories where a backup's rename is not made durable.
static UNSYNCED_BACKUPS: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Have each backup written into `dir` fail once its file has its name, or not.
pub fn fail_backup_sync(dir: &std::path::Path, on: bool) {
    toggle(&UNSYNCED_BACKUPS, dir, on);
}

pub(crate) fn backup_renamed(dir: &std::path::Path) -> std::io::Result<()> {
    if is_on(&UNSYNCED_BACKUPS, dir) {
        return Err(std::io::ErrorKind::Other.into());
    }
    Ok(())
}

/// Nodes that tell no other the digests of their state, and those that tell another's, by public
/// URL.
static HIDDEN_DIGESTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static OTHER_DIGESTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static OTHER_KIND_OF_DIGESTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn list_url(list: &Mutex<Vec<String>>, url: &str, on: bool) {
    if let Ok(mut l) = list.lock() {
        l.retain(|u| u != url);
        l.extend(on.then(|| url.to_owned()));
    }
}

/// Nodes that wait before they ask for a proof, and whether one does, by data directory.
static HELD_PROOFS: PerNode<(bool, bool)> = PerNode::new();

/// Have the node whose data directory is `data_dir` wait before it asks the voters for a proof, once
/// it read what is recorded of a difference between them, or go on.
pub fn hold_proofs(data_dir: &std::path::Path, on: bool) {
    HELD_PROOFS.set(data_dir, (on, false));
}

/// Whether that node waits there.
#[must_use]
pub fn holds_proofs(data_dir: &std::path::Path) -> bool {
    HELD_PROOFS.get(data_dir) == Some((true, true))
}

pub(crate) async fn wait_to_prove(data_dir: &std::path::Path) {
    let held = |h: &mut (bool, bool)| {
        h.1 = h.0;
        h.0
    };
    while HELD_PROOFS.update(data_dir, held) == Some(true) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Where a node waits that asks where logs end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndsAsked {
    Before,
    Answered,
}

/// Nodes that wait there, and whether one does, by data directory.
static HELD_ENDS: PerNode<(Option<EndsAsked>, bool)> = PerNode::new();

/// Have the node whose data directory is `data_dir` wait `at` that point, or go on.
pub fn hold_ends(data_dir: &std::path::Path, at: Option<EndsAsked>) {
    HELD_ENDS.set(data_dir, (at, false));
}

/// Whether that node waits there.
#[must_use]
pub fn holds_ends(data_dir: &std::path::Path) -> bool {
    HELD_ENDS.get(data_dir).is_some_and(|(_, waits)| waits)
}

pub(crate) async fn wait_at_ends(data_dir: &std::path::Path, here: EndsAsked) {
    let held = |h: &mut (Option<EndsAsked>, bool)| {
        h.1 = h.0 == Some(here);
        h.1
    };
    while HELD_ENDS.update(data_dir, held) == Some(true) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Have the node at `public_url` tell no other node its digests, or tell them again.
pub fn hide_digests(public_url: &str, on: bool) {
    list_url(&HIDDEN_DIGESTS, public_url, on);
}

/// Have the node at `public_url` tell the digests of another state than it has, or its own again.
pub fn tell_other_digests(public_url: &str, on: bool) {
    list_url(&OTHER_DIGESTS, public_url, on);
}

/// Have the node at `public_url` tell digests of another version, or its own again.
pub fn tell_digests_of_another_kind(public_url: &str, on: bool) {
    list_url(&OTHER_KIND_OF_DIGESTS, public_url, on);
}

/// What the node at `public_url` tells of a group it has `heard` of here.
pub(crate) fn told_digests(
    public_url: &str,
    mut heard: crate::node::digests::Heard,
) -> Option<crate::node::digests::Heard> {
    let listed = |l: &Mutex<Vec<String>>| l.lock().is_ok_and(|l| l.iter().any(|u| u == public_url));
    if listed(&HIDDEN_DIGESTS) {
        return None;
    }
    if listed(&OTHER_KIND_OF_DIGESTS) {
        heard.digests.version += 1;
    }
    if listed(&OTHER_DIGESTS) {
        let other = calimero_log::StateDigest::of_row(b"another", b"state");
        let digests = &mut heard.digests;
        for d in digests.recorded.iter_mut().chain([&mut digests.applied]) {
            d.digest = d.digest.plus(other);
        }
    }
    Some(heard)
}

/// The time each node's backups go by, Unix seconds, by data directory.
static BACKUP_CLOCKS: PerNode<u64> = PerNode::new();

/// Have the backups of the node of `data_dir` go by the time `at`, not by the clock.
pub fn backup_clock(data_dir: &std::path::Path, at: u64) {
    BACKUP_CLOCKS.set(data_dir, at);
}

pub(crate) fn backup_clock_of(data_dir: &std::path::Path) -> Option<u64> {
    BACKUP_CLOCKS.get(data_dir)
}

/// Directories of packs whose writer stops after a step, as a crash there would stop it.
static STOPPED_PIECES: PerNode<Option<crate::node::pieces::Step>> = PerNode::new();

/// Have the writer of the packs in `dir` stop after `step`, or not (`None`).
pub fn stop_pieces(dir: &std::path::Path, step: Option<crate::node::pieces::Step>) {
    STOPPED_PIECES.set(dir, step);
}

pub(crate) fn pieces_stop(dir: &std::path::Path, step: crate::node::pieces::Step) -> bool {
    STOPPED_PIECES.get(dir) == Some(Some(step))
}

/// Directories of packs that are damaged as they get their name.
static DAMAGED_PACKS: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Have each pack written into `dir` be another file than was written, or not.
pub fn damage_packs(dir: &std::path::Path, on: bool) {
    toggle(&DAMAGED_PACKS, dir, on);
}

#[expect(clippy::disallowed_methods, reason = "a test's pack")]
pub(crate) fn damage_pack(dir: &std::path::Path, name: &str) -> std::io::Result<()> {
    if !is_on(&DAMAGED_PACKS, dir) {
        return Ok(());
    }
    let path = dir.join(name);
    let mut bytes = std::fs::read(&path)?;
    // The first piece: the table, by which alone it opens, stays whole.
    if let Some(byte) = bytes.get_mut(60) {
        *byte ^= 1;
    }
    std::fs::write(path, bytes)
}

/// The apps whose log does not read for a pack.
static UNREAD_PIECES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Have the log of `app` not read while a pack is written, or read again.
pub fn fail_piece(app: &str, on: bool) {
    if let Ok(mut u) = UNREAD_PIECES.lock() {
        u.retain(|a| a != app);
        u.extend(on.then(|| app.to_owned()));
    }
}

static SLOW_PIECES: PerNode<Duration> = PerNode::new();

/// Have each read of a log for a pack take `delay` longer on the node of `data_dir`; a new `delay`
/// counts for a read held now too.
pub fn slow_pieces(data_dir: &std::path::Path, delay: Duration) {
    SLOW_PIECES.set(data_dir, delay);
}

pub(crate) fn read_piece(data_dir: &std::path::Path, app: &str) -> std::io::Result<()> {
    let began = std::time::Instant::now();
    while (SLOW_PIECES.get(data_dir)).is_some_and(|delay| began.elapsed() < delay) {
        std::thread::sleep(Duration::from_millis(10));
    }
    if UNREAD_PIECES
        .lock()
        .is_ok_and(|u| u.iter().any(|a| a == app))
    {
        return Err(std::io::ErrorKind::Other.into());
    }
    Ok(())
}

/// Backup directories whose file writes take long, each with its delay, and
/// how many writes wait there now.
static SLOW_BACKUP_FILES: Mutex<Vec<(std::path::PathBuf, Duration, usize)>> =
    Mutex::new(Vec::new());

/// Make each file a backup writes into `dir` (a snapshot copy, kept code, a
/// segment, the kept cluster key) hold the thread that writes it for `delay`, or until
/// [`heal_backup_files`], as a slow or contended disk's copy and fsync would; a new `delay` counts
/// for a write held now too.
/// [`backup_file_waiting`] says whether one waits meanwhile.
pub fn slow_backup_files(dir: &std::path::Path, delay: Duration) {
    if let Ok(mut s) = SLOW_BACKUP_FILES.lock() {
        s.retain(|(d, ..)| d != dir);
        s.push((dir.to_owned(), delay, 0));
    }
}

/// How much of the disk is free, in percent, by a directory on it.
static FREE_DISKS: PerNode<u64> = PerNode::new();

/// Has the node of `data_dir` find its disk low, or not; not, unless a test said so.
pub fn low_disk(data_dir: &std::path::Path, low: bool) {
    disk_free(data_dir, if low { 10 } else { 100 });
}

/// Has the disk `dir` is on be one of 100 GiB of which `percent` are free.
pub fn disk_free(dir: &std::path::Path, percent: u64) {
    FREE_DISKS.set(dir, percent);
}

/// The free and all bytes [`disk_free`] said, never how full the machine that runs the tests is:
/// `Some(None)` where no test said it.
#[allow(clippy::option_option, reason = "outside, that no disk is asked")]
pub(crate) fn disk_free_of(dir: &std::path::Path) -> Option<Option<(u64, u64)>> {
    let percent = FREE_DISKS.get(dir);
    Some(percent.map(|p| (p << 30, 100 << 30)))
}

/// Let backup files into `dir` be written at the disk's speed again, a write
/// held now included.
pub fn heal_backup_files(dir: &std::path::Path) {
    if let Ok(mut s) = SLOW_BACKUP_FILES.lock() {
        s.retain(|(d, ..)| d != dir);
    }
}

/// Whether a backup file write into `dir` waits now where [`slow_backup_files`] holds it.
#[must_use]
pub fn backup_file_waiting(dir: &std::path::Path) -> bool {
    SLOW_BACKUP_FILES
        .lock()
        .is_ok_and(|s| s.iter().any(|(d, _, n)| d == dir && *n > 0))
}

/// How many backup file writes into `dir` wait now where [`slow_backup_files`] holds them.
#[must_use]
pub fn backup_files_waiting(dir: &std::path::Path) -> usize {
    SLOW_BACKUP_FILES
        .lock()
        .map_or(0, |s| s.iter().find(|(d, ..)| d == dir).map_or(0, |e| e.2))
}

/// Where a backup writes a file into `dir`: holds the thread as
/// [`slow_backup_files`] says, nothing otherwise.
pub(crate) fn backup_file_write(dir: &std::path::Path) {
    let slowed = |n: isize| {
        let mut s = SLOW_BACKUP_FILES.lock().ok()?;
        let e = s.iter_mut().find(|(d, ..)| d == dir)?;
        e.2 = e.2.saturating_add_signed(n);
        Some(e.1)
    };
    if slowed(1).is_none() {
        return;
    }
    let started = std::time::Instant::now();
    while slowed(0).is_some_and(|delay| started.elapsed() < delay) {
        std::thread::sleep(Duration::from_millis(1));
    }
    let _left = slowed(-1);
}

/// Backup directories where a backup holds once it has listed the groups it backs up, each
/// with how many backups wait there now.
static HELD_BACKUPS: Mutex<Vec<(std::path::PathBuf, usize)>> = Mutex::new(Vec::new());

/// Make a backup into `dir` hold once it has listed the groups it backs up, until
/// [`release_backups`]: a test changes which groups the node holds meanwhile. With the directory
/// of one subject in it, only that subject's backup holds, before its snapshot is taken; with
/// `sealed` in that one, a full copy holds once its state is sealed. [`backup_held`] says whether one waits there.
pub fn hold_backups(dir: &std::path::Path) {
    if let Ok(mut h) = HELD_BACKUPS.lock() {
        h.retain(|(d, _)| d != dir);
        h.push((dir.to_owned(), 0));
    }
}

/// Let backups into `dir` go on, one held now included.
pub fn release_backups(dir: &std::path::Path) {
    if let Ok(mut h) = HELD_BACKUPS.lock() {
        h.retain(|(d, _)| d != dir);
    }
}

/// Whether a backup into `dir` waits now where [`hold_backups`] holds it.
#[must_use]
pub fn backup_held(dir: &std::path::Path) -> bool {
    HELD_BACKUPS
        .lock()
        .is_ok_and(|h| h.iter().any(|(d, n)| d == dir && *n > 0))
}

/// Where a backup into `dir` has listed its groups: waits while [`hold_backups`] holds it.
pub(crate) async fn backup_listed(dir: &std::path::Path) {
    let held = |n: isize| {
        let mut h = HELD_BACKUPS.lock().ok()?;
        let e = h.iter_mut().find(|(d, _)| d == dir)?;
        e.1 = e.1.saturating_add_signed(n);
        Some(())
    };
    if held(1).is_none() {
        return;
    }
    while held(0).is_some() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Where a full copy into `dir` has its state sealed: waits while [`hold_backups`] holds it.
pub(crate) async fn copy_sealed(dir: &std::path::Path) {
    backup_listed(&dir.join("sealed")).await;
}

/// Founders cut while they found their cluster ([`cut_founding`]), by data directory: at which
/// step, and whether the step fails (else it holds).
static CUT_FOUNDINGS: Mutex<Vec<(std::path::PathBuf, &'static str, bool)>> = Mutex::new(Vec::new());

/// Cut the founder on `data_dir` at a step: once it `"noted"` how it founds, before it writes the
/// `"genesis"`, once it has the `"genesis applied"`, once a restored state is `"switched in"`, or
/// before an organization's `"tenant restore"`. `at` names the step and whether it fails there,
/// else it holds until `None`.
pub fn cut_founding(data_dir: &std::path::Path, at: Option<(&'static str, bool)>) {
    if let Ok(mut c) = CUT_FOUNDINGS.lock() {
        c.retain(|(d, ..)| d != data_dir);
        if let Some((step, fails)) = at {
            c.push((data_dir.to_owned(), step, fails));
        }
    }
}

/// Where the founder on `data_dir` reached `step`: holds or fails as [`cut_founding`] says.
pub(crate) async fn founding_reached(data_dir: &std::path::Path, step: &str) -> eyre::Result<()> {
    let cut = || {
        let c = CUT_FOUNDINGS.lock().ok()?;
        let found = c.iter().find(|(d, s, _)| d == data_dir && *s == step);
        found.map(|(.., fails)| *fails)
    };
    while let Some(fails) = cut() {
        eyre::ensure!(!fails, "cut once {step}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Ok(())
}

/// Nodes that hold the actions they start, by public URL, each with whether one waits there.
static HELD_ACTIONS: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());

/// Make the actions the node at `url` starts wait before they read their app's secrets, until
/// [`release_actions`]. [`action_held`] says whether one waits there.
pub fn hold_actions(url: &str) {
    if let Ok(mut h) = HELD_ACTIONS.lock() {
        h.push((url.to_owned(), false));
    }
}

/// Let the actions of the node at `url` go on, those held now included.
pub fn release_actions(url: &str) {
    if let Ok(mut h) = HELD_ACTIONS.lock() {
        h.retain(|(u, _)| u != url);
    }
}

/// Whether an action waits now where [`hold_actions`] holds it.
#[must_use]
pub fn action_held(url: &str) -> bool {
    HELD_ACTIONS
        .lock()
        .is_ok_and(|h| h.iter().any(|(u, waits)| u == url && *waits))
}

/// Where the node at `url` starts an action: waits while [`hold_actions`] holds it.
pub(crate) async fn action_starts(url: &str) {
    let held = || {
        let mut h = HELD_ACTIONS.lock().ok()?;
        h.iter_mut().find(|(u, _)| u == url)?.1 = true;
        Some(())
    };
    while held().is_some() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Whether every node in this process fails to take a restore point ([`fail_restore_points`]).
static FAIL_RESTORE_POINTS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Make every node started in this process answer `503` when asked to take a restore
/// point (`Node::copy_state_here`), as a replica does while it is down or its
/// group has no snapshot yet, so a test sees what a passing failure before an upgrade
/// leaves behind. `false` puts it back.
pub fn fail_restore_points(fail: bool) {
    FAIL_RESTORE_POINTS.store(fail, std::sync::atomic::Ordering::SeqCst);
}

/// Whether [`fail_restore_points`] is on.
pub(crate) fn restore_points_fail() -> bool {
    FAIL_RESTORE_POINTS.load(std::sync::atomic::Ordering::SeqCst)
}

/// The packages whose new instances get `init` arguments it cannot read ([`break_init`]).
static BROKEN_INIT: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Make every instance of `package` created in this process from now on fail its `init`
/// (`INIT_FAILED`), as a release whose `init` refuses would; `false` puts it back.
pub fn break_init(package: &str, broken: bool) {
    if let Ok(mut b) = BROKEN_INIT.lock() {
        b.retain(|p| p != package);
        if broken {
            b.push(package.to_owned());
        }
    }
}

/// Whether [`break_init`] holds for `package`.
pub(crate) fn init_broken(package: &str) -> bool {
    BROKEN_INIT
        .lock()
        .is_ok_and(|b| b.iter().any(|p| p == package))
}

/// How many of a node's automatic-update passes run now, and the most that ever ran at once.
static AUTO_UPDATE_PASSES: PerNode<(usize, usize)> = PerNode::new();

/// The most automatic-update passes (`Node::auto_update_once`) that ran at once on the node whose
/// data directory is `data_dir`, so a test sees whether a pass ever overlaps another.
#[must_use]
pub fn most_auto_update_passes_at_once(data_dir: &std::path::Path) -> usize {
    AUTO_UPDATE_PASSES.get(data_dir).map_or(0, |p| p.1)
}

/// Counts an automatic-update pass of a node from its start until it is dropped.
pub(crate) struct AutoUpdatePass(std::path::PathBuf);

impl AutoUpdatePass {
    pub(crate) fn start(data_dir: &std::path::Path) -> Self {
        let counted = AUTO_UPDATE_PASSES.update(data_dir, |p| {
            p.0 += 1;
            p.1 = p.1.max(p.0);
        });
        if counted.is_none() {
            AUTO_UPDATE_PASSES.set(data_dir, (1, 1));
        }
        Self(data_dir.to_owned())
    }
}

impl Drop for AutoUpdatePass {
    fn drop(&mut self) {
        let _r = AUTO_UPDATE_PASSES.update(&self.0, |p| p.0 = p.0.saturating_sub(1));
    }
}

/// Nodes whose strong views' read-index rounds ask a node of the test's choosing, by public
/// URL: the URL they ask, and how long a round holds its turn before it asks.
static MISLED_READ_ROUNDS: Mutex<Vec<(String, String, Duration)>> = Mutex::new(Vec::new());

/// Make each read-index round of the strong views on the node at `public_url`
/// (`Node::app_read_round`) hold its turn for `delay`, then ask the node at `leader_url` for
/// the read index, as a replica does that still believes `leader_url` leads in a leadership
/// change. Two nodes misled toward each other forward their rounds to each other. `None`
/// lifts it.
pub fn mislead_read_rounds(public_url: &str, leader: Option<(&str, Duration)>) {
    if let Ok(mut m) = MISLED_READ_ROUNDS.lock() {
        m.retain(|(u, ..)| u != public_url);
        if let Some((leader_url, delay)) = leader {
            m.push((public_url.to_owned(), leader_url.to_owned(), delay));
        }
    }
}

/// The leader and delay [`mislead_read_rounds`] set for the node at `public_url`.
pub(crate) fn misled_read_round(public_url: &str) -> Option<(String, Duration)> {
    MISLED_READ_ROUNDS
        .lock()
        .ok()?
        .iter()
        .find(|(u, ..)| u == public_url)
        .map(|(_, l, d)| (l.clone(), *d))
}

/// How many more answers a node loses to appends by which a leader removes itself, by public URL and
/// that leader's id.
static LOST_REMOVALS: Mutex<Vec<(String, u64, u32)>> = Mutex::new(Vec::new());

/// Lose the next `answers` of the node at `public_url` to an append by which `leader` removes itself
/// from the system group: the entry is written, and the leader gets `503`, as when an answer is late.
pub fn lose_removal_answers(public_url: &str, leader: u64, answers: u32) {
    if let Ok(mut l) = LOST_REMOVALS.lock() {
        l.retain(|(u, ..)| u != public_url);
        l.push((public_url.to_owned(), leader, answers));
    }
}

/// Whether [`lose_removal_answers`] loses the answer to `rpc` of the node at `public_url`.
pub(crate) fn removal_answer_lost(public_url: &str, rpc: &calimero_log::RpcRequest) -> bool {
    if !rpc.removes_sender() {
        return false;
    }
    let Ok(mut l) = LOST_REMOVALS.lock() else {
        return false;
    };
    let left = l
        .iter_mut()
        .find(|(u, leader, n)| u == public_url && rpc.sender() == Some(*leader) && *n > 0);
    left.map(|(.., n)| *n -= 1).is_some()
}

/// Where [`park_removal`] stops a removal's second step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemovalStep {
    /// The operator's request found no group voting on the node, and has not struck it yet.
    GroupsChecked,
    /// The voters left are chosen, and the fleet is not looked at again yet.
    VotersChosen,
    /// A background pass took its last look at the fleet and is about to change the group.
    Leaving,
    /// A background pass is about to add a registered node to the group.
    Admitting,
    /// The node is about to drop its copy of a tenant group it is no longer meant to hold.
    DroppingCopy,
}

/// Nodes whose next removal is parked, by public URL, at which step, and whether it is there yet.
static PARKED_REMOVALS: Mutex<Vec<(String, RemovalStep, bool)>> = Mutex::new(Vec::new());

/// Park the next removal of the node at `public_url` at `step` until [`release_removal`], so a
/// test can change the fleet meanwhile.
pub fn park_removal(public_url: &str, step: RemovalStep) {
    if let Ok(mut p) = PARKED_REMOVALS.lock() {
        p.push((public_url.to_owned(), step, false));
    }
}

/// Whether the pass [`park_removal`] waits for is parked.
pub fn removal_is_parked(public_url: &str) -> bool {
    PARKED_REMOVALS
        .lock()
        .is_ok_and(|p| p.iter().any(|(u, _, there)| u == public_url && *there))
}

/// Let the parked pass of the node at `public_url` go on.
pub fn release_removal(public_url: &str) {
    if let Ok(mut p) = PARKED_REMOVALS.lock() {
        p.retain(|(u, ..)| u != public_url);
    }
}

pub(crate) async fn removal_parked(public_url: &str, step: RemovalStep) {
    loop {
        {
            let Ok(mut parked) = PARKED_REMOVALS.lock() else {
                return;
            };
            let here = |p: &&mut (String, RemovalStep, bool)| p.0 == public_url && p.1 == step;
            let Some((.., there)) = parked.iter_mut().find(here) else {
                return;
            };
            *there = true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Nodes that hold requests for the cluster key once they attested the asker, by public URL, and
/// how many wait there.
static HELD_KEY_REQUESTS: PerNode<(bool, u32)> = PerNode::new();

/// Have the node at `public_url` hold requests for the cluster key once it attested the asker, until
/// `hold` is `false`.
pub fn hold_key_requests(public_url: &str, hold: bool) {
    HELD_KEY_REQUESTS.set(public_url, (hold, 0));
}

/// How many requests wait at [`hold_key_requests`].
#[must_use]
pub fn key_requests_waiting(public_url: &str) -> usize {
    HELD_KEY_REQUESTS
        .get(public_url)
        .map_or(0, |(_, n)| n as usize)
}

pub(crate) async fn key_request_attested(public_url: &str) {
    park(&HELD_KEY_REQUESTS, public_url.as_ref()).await;
}

/// Nodes that finish no removal in the background, by public URL.
static HELD_REMOVALS: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Have a peer that applied the system log up to `applied` tell `node`, with `status`, that it was
/// removed.
pub fn tell_removed(node: &crate::Node, status: reqwest::StatusCode, applied: u64) {
    let told = serde_json::json!({
        "error": crate::node::CALLER_REMOVED, "details": { "applied": applied },
    });
    let _refused = node.heed_removal(status, &told);
}

/// The status and body the peer at `addr` answers `node` with, as it sent them.
pub async fn peer_answers(node: &crate::Node, addr: &str) -> eyre::Result<(u16, String)> {
    let json = (
        reqwest::header::CONTENT_TYPE,
        reqwest::header::HeaderValue::from_static("application/json"),
    );
    let headers = [json].into_iter().collect();
    let asked = node.peer_relay(
        addr,
        reqwest::Method::POST,
        "internal/clock",
        headers,
        "{}".into(),
    );
    let answer = asked.await?;
    Ok((answer.status().as_u16(), answer.text().await?))
}

/// Nodes that answer no other node, by public URL.
static FROZEN: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Make the node at `public_url` take every request of another node and answer none, as a
/// suspended process, until `on` is `false`. What it sends itself still goes out.
pub fn freeze(public_url: &str, on: bool) {
    toggle(&FROZEN, public_url, on);
}

/// Waits while [`freeze`] holds the node at `public_url`.
pub(crate) async fn frozen(public_url: &str) {
    while is_on(&FROZEN, public_url) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Nodes that take each Raft request late, by public URL.
static SLOW_RAFT: PerNode<Duration> = PerNode::new();

/// Make the node at `public_url` take each Raft request only after `delay`.
pub fn slow_raft(public_url: &str, delay: Duration) {
    SLOW_RAFT.set(public_url, delay);
}

pub(crate) async fn raft_delayed(public_url: &str) {
    if let Some(delay) = SLOW_RAFT.get(public_url) {
        tokio::time::sleep(delay).await;
    }
}

/// Keep the node at `public_url` from finishing a half-done removal unasked, until `hold` is
/// `false`.
pub fn hold_removals(public_url: &str, hold: bool) {
    toggle(&HELD_REMOVALS, public_url, hold);
}

pub(crate) fn removals_held(public_url: &str) -> bool {
    is_on(&HELD_REMOVALS, public_url)
}

/// Clusters whose tenant and session groups keep the voters they have.
static HELD_PLACED_VOTERS: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Keep the voters of `cluster`'s tenant and session groups where they are, until `hold` is
/// `false`.
pub fn hold_placed_voters(cluster: &str, hold: bool) {
    toggle(&HELD_PLACED_VOTERS, cluster, hold);
}

pub(crate) fn placed_voters_held(cluster: &str) -> bool {
    is_on(&HELD_PLACED_VOTERS, cluster)
}

/// Clusters whose nodes record no tenant or session group as formed on root.
static HELD_FORMED_MARKS: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Keep the nodes of `cluster` from recording a tenant or session group as formed on root, until
/// `hold` is `false`.
pub fn hold_formed_marks(cluster: &str, hold: bool) {
    toggle(&HELD_FORMED_MARKS, cluster, hold);
}

pub(crate) fn formed_marks_held(cluster: &str) -> bool {
    is_on(&HELD_FORMED_MARKS, cluster)
}

/// Raft groups a node refuses every Raft message for, by its public URL.
static HELD_RAFT: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());

/// Make the node at `public_url` refuse every Raft message for `group` (`503`), as a node
/// the leader cannot reach yet, until `hold` is `false`. A test that restarts a follower and
/// reads its local state holds the app's group first, so the follower is still behind when
/// the test reads it, however fast the leader replicates.
pub fn hold_raft(public_url: &str, group: u64, hold: bool) {
    if let Ok(mut h) = HELD_RAFT.lock() {
        h.retain(|(u, g)| !(u == public_url && *g == group));
        if hold {
            h.push((public_url.to_owned(), group));
        }
    }
}

/// Senders whose Raft messages a node refuses, by its public URL.
static HELD_SENDERS: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Make the node at `public_url` refuse every Raft message from node `from` (`503`) unread, so
/// `from` learns nothing of the group from its answers, until `hold` is `false`.
pub fn hold_raft_from(public_url: &str, from: u64, hold: bool) {
    toggle(
        &HELD_SENDERS,
        std::path::Path::new(public_url).join(from.to_string()),
        hold,
    );
}

/// Whether [`hold_raft_from`] holds the messages from node `from` on the node at `public_url`.
pub(crate) fn raft_from_held(public_url: &str, from: u64) -> bool {
    is_on(
        &HELD_SENDERS,
        std::path::Path::new(public_url).join(from.to_string()),
    )
}

/// Raft groups whose voter changes a node keeps from settling, by its public URL.
static HELD_SETTLING: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Make the node at `public_url` refuse the second entry of each voter change of `group`, the one
/// that leaves the old voters out, until `hold` is `false`; it takes the first, heartbeats, and
/// what it has already.
pub fn hold_settling(public_url: &str, group: u64, hold: bool) {
    toggle(
        &HELD_SETTLING,
        std::path::Path::new(public_url).join(group.to_string()),
        hold,
    );
}

/// Whether [`hold_settling`] holds `rpc` on `node`.
pub(crate) fn settling_held(
    node: &crate::node::Node,
    group: u64,
    rpc: &calimero_log::RpcRequest,
) -> bool {
    let at = std::path::Path::new(&node.config.public_url).join(group.to_string());
    let held = is_on(&HELD_SETTLING, at);
    let copy = || node.system_family().into_iter().find(|g| g.id() == group);
    held && rpc.settles_voters(copy().and_then(|g| g.status().last_log))
}

/// Nodes that refuse a group's batched heartbeats too, by public URL.
static HELD_HEARTBEATS: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// [`hold_raft`] with the heartbeats that travel in a batch: the node hears nothing of `group`,
/// and the leader counts it as not answering.
pub fn silence_raft(public_url: &str, group: u64, hold: bool) {
    hold_raft(public_url, group, hold);
    toggle(
        &HELD_HEARTBEATS,
        std::path::Path::new(public_url).join(group.to_string()),
        hold,
    );
}

pub(crate) fn heartbeats_held(public_url: &str, group: u64) -> bool {
    is_on(
        &HELD_HEARTBEATS,
        std::path::Path::new(public_url).join(group.to_string()),
    )
}

/// Whether [`hold_raft`] holds `group` on the node at `public_url`.
pub(crate) fn raft_held(public_url: &str, group: u64) -> bool {
    HELD_RAFT
        .lock()
        .is_ok_and(|h| h.iter().any(|(u, g)| u == public_url && *g == group))
}

/// Refreshes held between reading their token and exchanging it, by the node's public URL: how
/// many more to hold, and how many wait there now.
static HELD_REFRESHES: Mutex<Vec<(String, u32, u32)>> = Mutex::new(Vec::new());

/// Make the next `refreshes` refreshes that would exchange a token on the node at `public_url`
/// wait once they read it, until [`release_refreshes`].
pub fn hold_refreshes(public_url: &str, refreshes: u32) {
    release_refreshes(public_url);
    if let Ok(mut h) = HELD_REFRESHES.lock() {
        h.push((public_url.to_owned(), refreshes, 0));
    }
}

/// Lets go what [`hold_refreshes`] holds on the node at `public_url`.
pub fn release_refreshes(public_url: &str) {
    if let Ok(mut h) = HELD_REFRESHES.lock() {
        h.retain(|(u, ..)| u != public_url);
    }
}

/// How many refreshes wait on the node at `public_url` ([`hold_refreshes`]).
#[must_use]
pub fn refreshes_waiting(public_url: &str) -> u32 {
    HELD_REFRESHES
        .lock()
        .ok()
        .and_then(|h| h.iter().find(|(u, ..)| u == public_url).map(|h| h.2))
        .unwrap_or_default()
}

/// Waits while [`hold_refreshes`] holds this refresh.
pub(crate) async fn pass_refresh(public_url: &str) {
    let held = HELD_REFRESHES.lock().is_ok_and(|mut h| {
        let mine = h
            .iter_mut()
            .find(|(u, more, _)| u == public_url && *more > 0);
        mine.map(|(_, more, waiting)| (*more, *waiting) = (*more - 1, *waiting + 1))
            .is_some()
    });
    while held && refreshes_waiting(public_url) > 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Nodes that open no session group, by their public URL.
static CLOSED_SESSIONS: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Make the node at `public_url` find no session group open on it while `closed`, as one that
/// just started.
pub fn close_session_groups(public_url: &str, closed: bool) {
    toggle(&CLOSED_SESSIONS, public_url, closed);
}

/// Whether [`close_session_groups`] closed them on the node at `public_url`.
pub(crate) fn session_groups_closed(public_url: &str) -> bool {
    is_on(&CLOSED_SESSIONS, public_url)
}

/// How many forwarded token exchanges a node still answers as if it had not, by its public URL.
static LOST_EXCHANGES: PerNode<u32> = PerNode::new();

/// Lose the node at `public_url`'s next `answers` answers to a token exchange another node
/// forwarded to it, after it decided each.
pub fn lose_exchange_answers(public_url: &str, answers: u32) {
    LOST_EXCHANGES.set(public_url, answers);
}

/// How many answers the node at `public_url` still loses ([`lose_exchange_answers`]).
#[must_use]
pub fn exchange_answers_to_lose(public_url: &str) -> u32 {
    LOST_EXCHANGES.get(public_url).unwrap_or_default()
}

/// Whether [`lose_exchange_answers`] loses this answer.
pub(crate) fn exchange_answer_lost(public_url: &str) -> bool {
    let lost = LOST_EXCHANGES.update(public_url, |n| {
        let lost = *n > 0;
        *n -= u32::from(lost);
        lost
    });
    lost == Some(true)
}

/// Which forwarded system writes a node refuses, by its public URL, and the time each it
/// refused was given.
static REFUSED_WRITES: Mutex<Vec<(String, WriteFilter, Vec<Duration>)>> = Mutex::new(Vec::new());

/// What [`refuse_writes`] answers a system write with, if it refuses it.
pub type WriteFilter = fn(&crate::system::SystemCmd) -> Option<crate::error::ApiError>;

/// Make the node at `public_url` answer the system writes another node forwards to it as
/// `refused` does, before it proposes them, until `None`.
pub fn refuse_writes(public_url: &str, refused: Option<WriteFilter>) {
    if let Ok(mut r) = REFUSED_WRITES.lock() {
        r.retain(|(u, ..)| u != public_url);
        r.extend(refused.map(|f| (public_url.to_owned(), f, Vec::new())));
    }
}

/// The time each write the node at `public_url` refused since [`refuse_writes`] was given.
#[must_use]
pub fn refused_writes(public_url: &str) -> Vec<Duration> {
    let refused = REFUSED_WRITES.lock().ok();
    refused
        .and_then(|r| {
            r.iter()
                .find(|(u, ..)| u == public_url)
                .map(|r| r.2.clone())
        })
        .unwrap_or_default()
}

/// The answer [`refuse_writes`] gives `cmd`, which there was `within` for.
pub(crate) fn write_refused(
    public_url: &str,
    cmd: &crate::system::SystemCmd,
    within: Duration,
) -> Option<crate::error::ApiError> {
    let mut refused = REFUSED_WRITES.lock().ok()?;
    let (_, answer, given) = refused.iter_mut().find(|(u, ..)| u == public_url)?;
    let answer = answer(cmd)?;
    given.push(within);
    Some(answer)
}

/// How many writes a node made for another and answered as if it had not, by its public URL.
static LOST_WRITTEN: PerNode<u32> = PerNode::new();

/// Make the node at `public_url` answer `503` to each write it makes for a node that passed it on.
pub fn lose_written_answers(public_url: &str) {
    LOST_WRITTEN.set(public_url, 0);
}

/// How many answers [`lose_written_answers`] lost.
#[must_use]
pub fn written_answers_lost(public_url: &str) -> u32 {
    LOST_WRITTEN.get(public_url).unwrap_or_default()
}

pub(crate) fn written_answer_lost(public_url: &str) -> Option<crate::error::ApiError> {
    LOST_WRITTEN.set(public_url, LOST_WRITTEN.get(public_url)? + 1);
    Some(crate::error::ApiError::unavailable(
        "a test lost this answer",
    ))
}

/// Nodes whose channels to a peer take a time to open, by their public URL.
static SLOW_CHANNELS: PerNode<Duration> = PerNode::new();

/// Make each request the node at `public_url` posts to a peer wait `delay` for its channel.
pub fn slow_channels(public_url: &str, delay: Duration) {
    SLOW_CHANNELS.set(public_url, delay);
}

/// Waits as [`slow_channels`] says.
pub(crate) async fn pass_channel(public_url: &str) {
    if let Some(delay) = SLOW_CHANNELS.get(public_url) {
        tokio::time::sleep(delay).await;
    }
}

/// How many token exchanges a node sent to the log, by its public URL.
static EXCHANGES_SENT: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Counts an exchange the node at `public_url` begins to send.
pub(crate) fn note_exchange(public_url: &str) {
    if let Ok(mut e) = EXCHANGES_SENT.lock() {
        e.push(public_url.to_owned());
    }
}

/// How many exchanges the refreshes on the node at `public_url` began to send so far.
#[must_use]
pub fn exchanges_sent(public_url: &str) -> usize {
    EXCHANGES_SENT
        .lock()
        .map_or(0, |e| e.iter().filter(|u| *u == public_url).count())
}

/// How long a refresh may take on a node, by its public URL.
static REFRESH_LIMITS: PerNode<Option<Duration>> = PerNode::new();

/// Give a refresh on the node at `public_url` `limit` instead of its own, until `None`.
pub fn limit_refreshes(public_url: &str, limit: Option<Duration>) {
    REFRESH_LIMITS.set(public_url, limit);
}

/// How long each write of a refresh may take on a node, by its public URL.
static REFRESH_WRITE_LIMITS: PerNode<Duration> = PerNode::new();

/// Give each write a refresh makes on the node at `public_url` at most `limit`, in place of
/// [`crate::node::SYSTEM_WRITE_TIMEOUT`]: on a node that is behind, one lasts until its limit.
pub fn limit_refresh_writes(public_url: &str, limit: Duration) {
    REFRESH_WRITE_LIMITS.set(public_url, limit);
}

/// The limit [`limit_refresh_writes`] set.
pub(crate) fn refresh_write_limit(public_url: &str) -> Option<Duration> {
    REFRESH_WRITE_LIMITS.get(public_url)
}

/// The limit [`limit_refreshes`] set.
pub(crate) fn refresh_limit(public_url: &str) -> Option<Duration> {
    REFRESH_LIMITS.get(public_url).flatten()
}

/// Nodes whose openings of a session group for a refresh wait, or fail so many times first, and
/// how many began.
static HELD_OPENINGS: Mutex<Vec<(String, usize, Option<usize>)>> = Mutex::new(Vec::new());

/// Make the tasks that open a session group for a refresh on the node at `public_url` wait
/// while `hold`.
pub fn hold_openings(public_url: &str, hold: bool) {
    if let Ok(mut h) = HELD_OPENINGS.lock() {
        h.retain(|(u, ..)| u != public_url);
        if hold {
            h.push((public_url.to_owned(), 0, None));
        }
    }
}

/// Close the session groups of the node at `public_url` until a refresh opened one there, which
/// fails `failures` times first.
pub fn open_after(public_url: &str, failures: usize) {
    if let Ok(mut h) = HELD_OPENINGS.lock() {
        h.retain(|(u, ..)| u != public_url);
        h.push((public_url.to_owned(), 0, Some(failures)));
    }
    close_session_groups(public_url, true);
}

/// How many openings began on the node at `public_url` since [`hold_openings`] or
/// [`open_after`]; `None` without either.
#[must_use]
pub fn openings_begun(public_url: &str) -> Option<usize> {
    let held = HELD_OPENINGS.lock().ok()?;
    held.iter()
        .find(|(u, ..)| u == public_url)
        .map(|(_, n, _)| *n)
}

/// Waits while [`hold_openings`] holds this opening; one that [`open_after`] fails finds its
/// group closed.
pub(crate) async fn pass_opening(public_url: &str) {
    let opens = HELD_OPENINGS.lock().is_ok_and(|mut h| {
        let mine = h.iter_mut().find(|(u, ..)| u == public_url);
        mine.is_some_and(|(_, begun, failures)| {
            *begun += 1;
            failures.is_some_and(|f| *begun > f)
        })
    });
    if opens {
        close_session_groups(public_url, false);
    }
    while opening_held(public_url) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Whether [`hold_openings`] holds the openings on the node at `public_url`.
fn opening_held(public_url: &str) -> bool {
    HELD_OPENINGS.lock().is_ok_and(|h| {
        h.iter()
            .any(|(u, _, failures)| u == public_url && failures.is_none())
    })
}

/// Nodes that bring no tenant's records to root's mirror, by their public URL.
static HELD_MIRRORS: Mutex<Vec<std::path::PathBuf>> = Mutex::new(Vec::new());

/// Make the node at `public_url` propose no mirror of a tenant to root, as a node that failed
/// between the tenant's commit and the mirror's, until `hold` is `false`. Named by its id, an
/// organization is held on every node.
pub fn hold_mirror(public_url: &str, hold: bool) {
    toggle(&HELD_MIRRORS, public_url, hold);
}

/// Whether [`hold_mirror`] holds the node at `public_url`.
pub(crate) fn mirror_held(public_url: &str) -> bool {
    is_on(&HELD_MIRRORS, public_url)
}

/// Nodes whose requests leave the invite's unbind to root's leader, by their public URL.
static SKIPPED_UNBINDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Make the requests of the node at `public_url` skip the unbind they take once their invite
/// may be spent (`Node::unbind_after_request`), as a node that failed right after the
/// sign-up's account would, until `skip` is `false`. Root's leader still drives it
/// (`Node::settle_sign_ups`).
pub fn skip_request_unbind(public_url: &str, skip: bool) {
    if let Ok(mut h) = SKIPPED_UNBINDS.lock() {
        h.retain(|u| u != public_url);
        if skip {
            h.push(public_url.to_owned());
        }
    }
}

/// Whether [`skip_request_unbind`] holds the node at `public_url`.
pub(crate) fn request_unbind_skipped(public_url: &str) -> bool {
    SKIPPED_UNBINDS
        .lock()
        .is_ok_and(|h| h.iter().any(|u| u == public_url))
}

/// Sign-ups held between their organization invite's redemption and their account, by the
/// node's public URL and the account name, each with whether one waits there now.
static HELD_SIGN_UPS: Mutex<Vec<(String, String, bool)>> = Mutex::new(Vec::new());

/// Make a sign-up as `name` on the node at `public_url` wait, once its organization invite is
/// redeemed and before it asks root for its account (`CreateAccount`), until `hold` is
/// `false`, as a sign-up does whose node is slow between the two writes.
/// [`sign_up_waiting`] says whether one waits meanwhile.
pub fn hold_sign_up(public_url: &str, name: &str, hold: bool) {
    if let Ok(mut h) = HELD_SIGN_UPS.lock() {
        h.retain(|(u, n, _)| !(u == public_url && n == name));
        if hold {
            h.push((public_url.to_owned(), name.to_owned(), false));
        }
    }
}

/// Whether a sign-up as `name` waits now where [`hold_sign_up`] holds it.
#[must_use]
pub fn sign_up_waiting(public_url: &str, name: &str) -> bool {
    HELD_SIGN_UPS
        .lock()
        .is_ok_and(|h| h.iter().any(|(u, n, w)| u == public_url && n == name && *w))
}

/// Where a sign-up as `name` has redeemed its organization invite: waits while
/// [`hold_sign_up`] holds it, returns at once otherwise.
pub(crate) async fn sign_up_redeemed(public_url: &str, name: &str) {
    let held = || {
        let mut h = HELD_SIGN_UPS.lock().ok()?;
        let e = h
            .iter_mut()
            .find(|(u, n, _)| u == public_url && n == name)?;
        e.2 = true;
        Some(())
    };
    while held().is_some() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Nodes placement never picks, by cluster name: the sparse mode of the cluster tests
/// (`tests/harness/cluster.rs`, `CALIMERO_TEST_SPARSE`) keeps the nodes its tests talk to
/// out of every tenant group and app, so each request reaches a node without a copy of the
/// organization it names and must be relayed
/// ([reads](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/reads.mdx)).
static UNPLACED: Mutex<Vec<(String, Vec<u64>)>> = Mutex::new(Vec::new());

/// Keep nodes `ids` of the cluster named `cluster` out of new tenant and session groups' voters
/// and of new apps' replicas, on every node of that cluster that places them.
pub fn never_place(cluster: &str, ids: &[u64]) {
    if let Ok(mut u) = UNPLACED.lock() {
        u.retain(|(c, _)| c != cluster);
        u.push((cluster.to_owned(), ids.to_vec()));
    }
}

/// Whether [`never_place`] keeps node `id` of the cluster named `cluster` out of placement.
pub(crate) fn unplaced(cluster: &str, id: u64) -> bool {
    UNPLACED
        .lock()
        .is_ok_and(|u| u.iter().any(|(c, ids)| c == cluster && ids.contains(&id)))
}

/// The organizations the node's updates page lists for `account`, as it reads them now.
pub async fn updates_page_orgs(node: &crate::node::Node, account: &str) -> Vec<String> {
    crate::consent_page::updates_page_orgs(node, account).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A timeout one test sets for its own node is not another node's, as tests in the `it`
    /// binary share one process.
    #[test]
    fn a_shared_http_timeout_is_only_its_own_nodes() {
        let ours = std::path::Path::new("/nonexistent/shared-http-timeout/ours");
        let theirs = std::path::Path::new("/nonexistent/shared-http-timeout/theirs");
        shared_http_timeout(ours, Duration::from_secs(3));
        assert_eq!(
            shared_http_timeout_override(ours),
            Some(Duration::from_secs(3))
        );
        assert_eq!(shared_http_timeout_override(theirs), None);
    }
}
