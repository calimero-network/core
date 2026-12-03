//! The test harness: the real component on the real wasmtime
//! engine with an in-memory host, so a passing test means the same as on a node.
//!
//! The harness plays the node's executor: it applies a logged invocation's diff only when
//! it ends `Ok`, gives every logged invocation a fresh `id_seq` (and a seed derived from
//! [`TestApp::seed`], so runs repeat), shows views the last logged entry's timestamp,
//! and resolves event audiences against the org when events are read.

mod directory;
mod linked;
#[cfg(feature = "releases")]
mod release;
mod scenario;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use calimero_app_engine_wasmtime::WasmtimeEngine;
use calimero_app_host::SearchMode as HostSearchMode;
use calimero_app_host::{
    blob_refs, stored_key as host_key, Audience as HostAudience, BlobHost, BlobInfo, Budget,
    Caller as HostCaller, Engine, Files, HostCore, Invocation, InvocationKind, MemoryFiles,
    MethodKind, OrgRole, Outcome, Prepared, SearchHit as HostHit, SearchHost, SearchPage,
    SearchQuery, Status, TimerCtx, UnitMeter, Usage,
};
use calimero_app_host::{
    entry_bytes, EntryIds, EntryOf, ENTRY_TOO_LARGE, MAX_ARGS_HEADER_BYTES, MAX_ENTRY_BYTES,
    MAX_PUBLIC_VALUE_BYTES,
};
use calimero_app_host::{ActionHost, ActionStart, HttpHost, DEFAULT_ACTION_WALL_SECS};
use calimero_primitives::search::{SearchMode as IndexMode, SearchOrder, SearchRequest};
use calimero_search::records::{record_prefix, TableSearch, GENERATION_PREFIX};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

pub use calimero_app_host::{HttpRequest, HttpResponse, TrapKind};

use crate::blob::BlobRef;
use crate::files::StreamPart;

pub use directory::{Org, ORG_ID, OWNER};
pub use linked::skip_unlinked_release;
#[cfg(feature = "releases")]
pub use release::release_component;
pub use scenario::{run_migration, run_scenario};

use directory::HarnessDir;

/// The harness's blobs: what `upload_blob` recorded; a grant is `"<id>.<expires_ms>"`.
struct HarnessBlobs(BTreeMap<[u8; 32], BlobInfo>);

impl BlobHost for HarnessBlobs {
    fn info(&self, id: &[u8; 32]) -> Option<BlobInfo> {
        self.0.get(id).cloned()
    }

    fn grant(&self, id: &[u8; 32], expires_ms: u64) -> String {
        format!("{}.{expires_ms}", hex32(id))
    }
}

/// The harness's search: the node's own index (`calimero-search`), built
/// from the run's state the first time a view queries a table, with the node's documents
/// (`calimero_search::records`) and the node's query, so hits, their order, scores, snippets
/// and paging are what a node answers for the same state.
struct HarnessSearch {
    state: Arc<BTreeMap<Vec<u8>, Vec<u8>>>,
    fields: BTreeMap<String, Vec<String>>,
    tables: Mutex<BTreeMap<String, Arc<TableSearch>>>,
}

impl HarnessSearch {
    fn new(state: Arc<BTreeMap<Vec<u8>, Vec<u8>>>, fields: BTreeMap<String, Vec<String>>) -> Self {
        Self {
            state,
            fields,
            tables: Mutex::default(),
        }
    }

    /// `table`'s index over the run's state, built once per run.
    fn table(&self, table: &str, fields: &[String]) -> Result<Arc<TableSearch>, String> {
        let mut tables = self.tables.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(t) = tables.get(table) {
            return Ok(Arc::clone(t));
        }
        let prefix = host_key(calimero_app_host::GENERATION, &record_prefix(table));
        let records = self
            .state
            .range(prefix.clone()..)
            .take_while(|(k, _)| k.starts_with(&prefix))
            .map(|(k, v)| (k.as_slice(), v.as_slice()));
        let built =
            Arc::new(TableSearch::build(table, fields, records).map_err(|e| e.to_string())?);
        let _prev = tables.insert(table.to_owned(), Arc::clone(&built));
        Ok(built)
    }
}

impl SearchHost for HarnessSearch {
    fn query(&self, q: &SearchQuery) -> Result<SearchPage, String> {
        let Some(fields) = self.fields.get(&q.table) else {
            return Err(format!("table {:?} declares no search fields", q.table));
        };
        let table = self.table(&q.table, fields)?;
        // The node's request (`calimero-node`'s `component::search::RunSearch`).
        let request = SearchRequest {
            index: q.table.clone(),
            query: q.text.clone(),
            mode: match q.mode {
                HostSearchMode::Words => IndexMode::Words,
                HostSearchMode::Prefix => IndexMode::Prefix,
                HostSearchMode::Substring => IndexMode::Substring,
                HostSearchMode::Fuzzy => IndexMode::Fuzzy,
            },
            filters: Vec::new(),
            order: SearchOrder::Relevance,
            cursor: q.cursor,
            limit: q.limit,
        };
        let response = table.search(&request).map_err(|e| e.to_string())?;
        Ok(SearchPage {
            hits: response
                .hits
                .into_iter()
                .filter_map(|h| {
                    let key = table.key(&h.id)?;
                    Some(HostHit {
                        key: key.get(GENERATION_PREFIX..)?.to_vec(),
                        score: h.score,
                        snippet: h.snippet,
                    })
                })
                .collect(),
            next: response.next_cursor,
            total: response.total,
        })
    }
}

/// The node's last check of a logged run: its log entry, JSON with keys and values in
/// base64, over `MAX_ENTRY_BYTES` is logged as a `HostDenied` trap with nothing applied,
/// whatever `MAX_RUN_BYTES` let through. The harness has no log, so it measures the entry
/// the node would write ([`calimero_app_host::entry_bytes`], pinned against the node's by
/// `the_host_cores_entry_size_is_the_logs`). Account names here are shorter than a node's
/// account ids, so an entry within a few bytes of the cap can still differ.
fn entry_checked(
    kind: InvocationKind,
    method: &str,
    args: &[u8],
    caller: &HostCaller,
    timer: Option<TimerCtx>,
    ids: EntryIds,
    out: Outcome,
) -> Outcome {
    // A run that timed out or could not be served is not logged; the client retries it.
    if matches!(
        out.status,
        Status::Trap {
            kind: TrapKind::Timeout | TrapKind::Unavailable,
            ..
        }
    ) {
        return out;
    }
    let bundle = "0".repeat(64);
    let of = match (kind, timer) {
        (InvocationKind::Timer, Some(t)) => EntryOf::Tick {
            timer: method,
            scheduled_ms: t.scheduled_ms,
            previous_ms: t.previous_ms,
        },
        (InvocationKind::Init, _) => EntryOf::Init { bundle: &bundle },
        // An action's own run writes nothing and is not an entry of its own.
        (InvocationKind::Action | InvocationKind::View | InvocationKind::Migrate, _) => return out,
        _ => EntryOf::Call {
            method,
            args,
            caller,
        },
    };
    if entry_bytes(of, ids, &out) <= MAX_ENTRY_BYTES {
        return out;
    }
    Outcome {
        status: Status::Trap {
            kind: TrapKind::HostDenied,
            detail: ENTRY_TOO_LARGE.to_owned(),
        },
        result: Vec::new(),
        diff: Vec::new(),
        events: Vec::new(),
        xcalls: Vec::new(),
        actions: Vec::new(),
        new_files: Vec::new(),
        published: Vec::new(),
        compute_starts: Vec::new(),
        compute_cancels: Vec::new(),
        ..out
    }
}

fn hex32(id: &[u8; 32]) -> String {
    use std::fmt::Write as _;
    id.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Why an invocation did not return a value.
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    /// The method returned a declared `AppError` (or the SDK refused: `NotAView`,
    /// `Forbidden`, `LoginRequired`, `BadArgs`, ..).
    App { code: String, fields: Value },
    /// The invocation trapped.
    Trap(TrapKind),
    /// The guest's result or an event's data was not valid JSON; the invocation is not applied.
    BadOutput(String),
    /// A `confirm` method was called without `.confirmed()`.
    ConfirmRequired,
    /// The platform refused before the app ran, with the node's HTTP status and API code
    /// (Rulings 32, 35): `401 UNAUTHENTICATED` for an anonymous caller (the harness app is an
    /// org app), `404 NOT_FOUND` for an account the app's org does not hold.
    Refused { status: u16, code: String },
}

const APP_ID: &str = "test-app";
/// The largest call arguments a node runs (`node::MAX_ARGS_BYTES`).
const MAX_ARGS_BYTES: usize = 512 * 1024;
/// Method names the node keeps for the platform (`node::RESERVED_PREFIX`).
const RESERVED_PREFIX: &str = "__";
/// The largest byte body a node takes for one call (`PART_BYTES`).
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
const TERM: u64 = 1;
/// The app key the harness signs under.
const MAC_KEY: [u8; 32] = [7; 32];

struct Logged {
    name: String,
    data: Value,
    audience: HostAudience,
    emitter: Option<String>,
    /// Who an org audience reached, fixed when the org changed after the emit.
    frozen: Option<Vec<String>>,
}

/// A real component with in-memory state, an org and a clock.
pub struct TestApp {
    engine: &'static WasmtimeEngine,
    prepared: Prepared,
    state: BTreeMap<Vec<u8>, Vec<u8>>,
    org: Org,
    now_ms: u64,
    last_entry_ms: u64,
    seed: u64,
    draws: u64,
    seq: u64,
    last_tick: BTreeMap<String, u64>,
    events: Vec<Logged>,
    usage: Usage,
    /// What the app's actions reported (`env::usage`).
    units: UnitMeter,
    blobs: BTreeMap<[u8; 32], BlobInfo>,
    outbox: Vec<SentXcall>,
    /// Actions logged runs started, with their caller, not run yet.
    started: Vec<(HostCaller, ActionStart)>,
    /// The person the run being finished passes on to the xcalls it sends.
    forwarding: Option<HostCaller>,
    next_action: u64,
    http: BTreeMap<String, HttpHandler>,
    /// `mock_app`'s handlers: the other apps synchronous xcalls reach.
    apps: BTreeMap<String, AppHandler>,
    /// Set while an action's sub-calls run: `allow(action)` methods are reachable.
    in_action: bool,
    files: MemoryFiles,
    stream: Vec<StreamPart>,
}

/// What `mock_app` answers another app's synchronous xcalls with: the JSON result, or
/// the failure as JSON (`{"code", "fields"}`, as a node reports the target's app error).
pub type AppHandler = Arc<dyn Fn(&OtherAppCall) -> Result<Value, Value> + Send + Sync>;

/// A synchronous xcall the app made, as `mock_app`'s handler sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct OtherAppCall {
    /// `true` for `xcall.view`, `false` for `xcall.call`.
    pub view: bool,
    /// The target method.
    pub method: String,
    /// The JSON arguments.
    pub args: Value,
    /// The key a node would log the call under (`xc:..`); empty for a view.
    pub key: String,
    /// The person the calling run serves (its own account or API key): a node runs the call
    /// as them, `env::via()` naming the calling app, when they granted the calling app this
    /// method of the target; else as the calling app.
    pub on_behalf_of: Option<crate::env::Caller>,
    /// Which of the run's batches (`xcall.batch`) it came in, from 0: xcalls the app awaited
    /// together (`app::join!`, `join_all`) share one, and a node runs them at once.
    pub batch: u32,
}

/// `mock_app`'s handlers, by app, the person the run that calls them serves, and the run's
/// batches so far.
struct HarnessApps(
    BTreeMap<String, AppHandler>,
    Option<HostCaller>,
    std::sync::atomic::AtomicU32,
);

impl HarnessApps {
    fn new(apps: BTreeMap<String, AppHandler>, person: Option<HostCaller>) -> Self {
        Self(apps, person, std::sync::atomic::AtomicU32::new(0))
    }

    /// The batch an xcall made now is in: a lone `call` or `view` (a component built before
    /// `xcall.batch`) is a batch of its own.
    fn this_batch(&self) -> u32 {
        self.2.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    fn sync(
        &self,
        app: &str,
        method: &str,
        args: &[u8],
        key: Option<&str>,
        batch: u32,
    ) -> Result<Vec<u8>, String> {
        let args: Value = serde_json::from_slice(args).map_err(|e| e.to_string())?;
        self.answer(
            app,
            &OtherAppCall {
                view: key.is_none(),
                method: method.to_owned(),
                args,
                key: key.unwrap_or_default().to_owned(),
                on_behalf_of: self.1.as_ref().map(sdk_caller),
                batch,
            },
        )
    }
}

/// The app's files with bytes egress off, as a node's are until the owner turns it on.
fn bytes_closed() -> MemoryFiles {
    let files = MemoryFiles::default();
    files.set_egress(false);
    files
}

/// The person a run's calls to other apps may run as (with their grant): its own caller
/// when that is an account or an API key, else none. A run another app called serves no one
/// it can pass on: only the person's own grant to that app lets it act as them.
fn forwarded(caller: &HostCaller) -> Option<HostCaller> {
    match caller {
        HostCaller::Account(_) | HostCaller::ApiKey { .. } => Some(caller.clone()),
        HostCaller::App(_)
        | HostCaller::Public
        | HostCaller::System
        | HostCaller::Visitor { .. } => None,
    }
}

fn sdk_caller(caller: &HostCaller) -> crate::env::Caller {
    match caller {
        HostCaller::Account(a) => crate::env::Caller::Account(a.clone()),
        HostCaller::ApiKey { key_id, account } => crate::env::Caller::ApiKey {
            key_id: key_id.clone(),
            account: account.clone(),
        },
        HostCaller::Public => crate::env::Caller::Public,
        HostCaller::System => crate::env::Caller::System,
        HostCaller::App(a) => crate::env::Caller::App(a.clone()),
        HostCaller::Visitor { link, key } => crate::env::Caller::Visitor {
            link: link.clone(),
            key: key.clone(),
        },
    }
}

impl HarnessApps {
    fn answer(&self, app: &str, call: &OtherAppCall) -> Result<Vec<u8>, String> {
        let handler = self
            .0
            .get(app)
            .ok_or_else(|| format!("no mock for app {app} (t.mock_app)"))?;
        handler(call)
            .map(|v| v.to_string().into_bytes())
            .map_err(|e| e.to_string())
    }
}

impl calimero_app_host::XcallHost for HarnessApps {
    fn key(&self) -> String {
        "harness".to_owned()
    }

    fn call(&self, app: &str, method: &str, args: &[u8], key: &str) -> Result<Vec<u8>, String> {
        self.sync(app, method, args, Some(key), self.this_batch())
    }

    fn view(&self, app: &str, method: &str, args: &[u8]) -> Result<Vec<u8>, String> {
        self.sync(app, method, args, None, self.this_batch())
    }

    /// One after another, as `mock_app`'s handlers are plain functions; each sees the batch
    /// it came in. The host core has already applied the node's limits and keys.
    fn batch(&self, requests: &[calimero_app_host::SyncXcall<'_>]) -> Vec<Result<Vec<u8>, String>> {
        let batch = self.this_batch();
        requests
            .iter()
            .map(|r| self.sync(r.app, r.method, r.args, r.key, batch))
            .collect()
    }
}

/// What `mock_http` answers a host's requests with.
pub type HttpHandler = Arc<dyn Fn(&HttpRequest) -> HttpResponse + Send + Sync>;

/// An action's view of the app: its sub-calls run on the harness itself, which the
/// action lends out while it runs (`TestApp::action`).
struct HarnessAction {
    app: Arc<std::sync::Mutex<TestApp>>,
    caller: HostCaller,
    key: String,
}

impl HarnessAction {
    fn with<R>(&self, f: impl FnOnce(&mut TestApp) -> R) -> R {
        let mut app = self
            .app
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        app.in_action = true;
        let out = f(&mut app);
        app.in_action = false;
        out
    }
}

fn failure_text(f: &Failure) -> String {
    match f {
        Failure::App { code, fields } => {
            serde_json::json!({ "code": code, "fields": fields }).to_string()
        }
        other => format!("{other:?}"),
    }
}

impl ActionHost for HarnessAction {
    fn key(&self) -> String {
        self.key.clone()
    }

    fn view(&self, method: &str, args: &[u8]) -> Result<Vec<u8>, String> {
        let args: Value = serde_json::from_slice(args).map_err(|e| e.to_string())?;
        self.with(|app| {
            app.caller(self.caller.clone())
                .view(method, args)
                .map(|v| v.to_string().into_bytes())
                .map_err(|f| failure_text(&f))
        })
    }

    fn call(&self, method: &str, args: &[u8], _key: &str) -> Result<Vec<u8>, String> {
        let args: Value = serde_json::from_slice(args).map_err(|e| e.to_string())?;
        self.with(|app| {
            app.caller(self.caller.clone())
                .call(method, args)
                .map(|v| v.to_string().into_bytes())
                .map_err(|f| failure_text(&f))
        })
    }
}

/// `mock_http`'s handlers, by host.
struct HarnessHttp(BTreeMap<String, HttpHandler>);

impl HttpHost for HarnessHttp {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, String> {
        let rest = request
            .url
            .split_once("://")
            .map_or(request.url.as_str(), |(_, r)| r);
        let host = rest.split(['/', ':', '?']).next().unwrap_or_default();
        let handler = self
            .0
            .get(host)
            .ok_or_else(|| format!("no mock for host {host} (t.mock_http)"))?;
        Ok(handler(request))
    }
}

/// An xcall a logged run sent, as the platform would deliver it.
#[derive(Clone, Debug, PartialEq)]
pub struct SentXcall {
    /// The target app.
    pub app: String,
    /// The target method.
    pub method: String,
    /// The JSON arguments.
    pub args: Value,
    /// The refs it carried (`env::xcall_with_bytes`), by id; empty for `env::xcall`.
    pub refs: Vec<String>,
    /// The person the sending run served: a node delivers the message as them when they
    /// granted the sending app the method (`t.deliver_for`).
    pub on_behalf_of: Option<crate::env::Caller>,
}

/// One engine and compile cache for the whole test process: compiled components are keyed by
/// their SHA-256, so tests share them. The cache directory lives until the process ends.
fn shared_engine() -> &'static WasmtimeEngine {
    static ENGINE: OnceLock<(WasmtimeEngine, tempfile::TempDir)> = OnceLock::new();
    &ENGINE
        .get_or_init(|| {
            // SAFETY: a test harness cannot continue without its engine; panicking fails the test.
            let dir = tempfile::tempdir().expect("harness cache dir");
            // The cache lives in a directory this process just created and owns, so a
            // fixed key is enough to authenticate its artifacts (a node also binds them to
            // bundle hash, engine version and config).
            // SAFETY: as above.
            let engine =
                WasmtimeEngine::new(dir.path().to_path_buf(), &[0; 32]).expect("wasmtime engine");
            (engine, dir)
        })
        .0
}

impl TestApp {
    /// Prepares `component` and runs `init` as the owner (`"owner"`) at `now_ms`.
    ///
    /// # Panics
    ///
    /// When the component is invalid or `init` fails: the test cannot start.
    #[must_use]
    pub fn new(component: &[u8], org: Org, now_ms: u64) -> Self {
        let engine = shared_engine();
        let prepared = engine
            // SAFETY: an unusable component fails the test at setup.
            .prepare("test-component", component)
            .unwrap_or_else(|e| panic!("harness: component not usable: {e}"));
        let mut app = Self {
            engine,
            prepared,
            state: BTreeMap::new(),
            org,
            now_ms,
            last_entry_ms: now_ms,
            seed: 0,
            draws: 0,
            seq: 0,
            last_tick: BTreeMap::new(),
            events: Vec::new(),
            usage: Usage::default(),
            units: UnitMeter::default(),
            blobs: BTreeMap::new(),
            outbox: Vec::new(),
            started: Vec::new(),
            forwarding: None,
            next_action: 0,
            http: BTreeMap::new(),
            apps: BTreeMap::new(),
            in_action: false,
            files: bytes_closed(),
            stream: Vec::new(),
        };
        let owner = HostCaller::Account(OWNER.to_owned());
        let res = app.run(InvocationKind::Init, owner, "init", Vec::new(), None);
        // SAFETY: a failing `init` fails the test at setup.
        res.unwrap_or_else(|f| panic!("harness: init failed: {f:?}"));
        app
    }

    /// Calls as a signed-in account.
    pub fn as_(&mut self, account: &str) -> As<'_> {
        self.caller(HostCaller::Account(account.to_owned()))
    }

    /// Calls with no account: only a `#[app::public_view]` view answers, as the node's
    /// `GET /apps/{app}/public/{method}` does, and only while bytes egress is on.
    pub fn anonymous(&mut self) -> As<'_> {
        self.caller(HostCaller::Public)
    }

    /// Calls as an anonymous visitor through public link `link`, with the visitor's
    /// Ed25519 public key `key` (hex): only `#[app::public]` methods answer.
    pub fn visitor(&mut self, link: &str, key: &str) -> As<'_> {
        self.caller(HostCaller::Visitor {
            link: link.to_owned(),
            key: key.to_owned(),
        })
    }

    /// Calls as the platform.
    pub fn system(&mut self) -> As<'_> {
        self.caller(HostCaller::System)
    }

    /// Calls with an API key acting for `account`.
    pub fn api_key(&mut self, key_id: &str, account: &str) -> As<'_> {
        self.caller(HostCaller::ApiKey {
            key_id: key_id.to_owned(),
            account: account.to_owned(),
        })
    }

    fn caller(&mut self, caller: HostCaller) -> As<'_> {
        As {
            app: self,
            caller,
            confirmed: false,
        }
    }

    /// Sets the clock.
    pub fn set_time(&mut self, ms: u64) {
        self.now_ms = ms;
    }

    /// Moves the clock forward.
    pub fn advance(&mut self, ms: u64) {
        self.now_ms = self.now_ms.saturating_add(ms);
    }

    /// Seeds the randomness of every later logged invocation; the same seed repeats a run.
    pub fn seed(&mut self, n: u64) {
        self.seed = n;
    }

    /// Switches the app to `component`, as a node's upgrade does: code only. The state,
    /// org, clock, events, blobs and files stay as they are and no method runs (there is no
    /// `#[app::migrate]` in this version), so every later call is the new code reading what
    /// the old code stored. Start the test on an earlier release's component (feature
    /// `releases`: `release_component` reads it from the release's `.mpk`) to test an
    /// upgrade against the state that release wrote; [`run_migration`] does both around a
    /// scenario file.
    ///
    /// # Errors
    ///
    /// `Refused { 400, "BAD_BUNDLE" }` when `component` cannot be prepared (a node refuses
    /// such a release before it installs it); the app keeps its component.
    pub fn upgrade(&mut self, component: &[u8]) -> Result<(), Failure> {
        self.prepared = self
            .engine
            .prepare("test-component", component)
            .map_err(|_| Failure::Refused {
                status: 400,
                code: "BAD_BUNDLE".to_owned(),
            })?;
        Ok(())
    }

    /// Runs the timer `method` for the slot at the current time; `previous` is the slot of
    /// the last tick of the same method.
    ///
    /// # Errors
    ///
    /// The tick's `Failure`.
    pub fn tick(&mut self, method: &str) -> Result<Value, Failure> {
        let previous = self.last_tick.get(method).copied();
        let ctx = TimerCtx {
            scheduled_ms: self.now_ms,
            previous_ms: previous,
        };
        let res = self.run(
            InvocationKind::Timer,
            HostCaller::System,
            method,
            Vec::new(),
            Some(ctx),
        );
        // A failed tick counts as applied, so it is not retried.
        if !matches!(
            res,
            Err(Failure::Trap(TrapKind::Timeout | TrapKind::Unavailable))
        ) {
            self.last_tick.insert(method.to_owned(), ctx.scheduled_ms);
        }
        res
    }

    /// The events `account` receives, audiences resolved now against the org.
    #[must_use]
    pub fn events_for(&self, account: &str) -> Vec<(String, Value)> {
        let role = self.org.role(account);
        self.events
            .iter()
            .filter(|e| match &e.audience {
                HostAudience::OrgMembers(_)
                | HostAudience::OrgAdmins(_)
                | HostAudience::Team(_)
                    if e.frozen.is_some() =>
                {
                    e.frozen
                        .as_ref()
                        .is_some_and(|f| f.iter().any(|a| a == account))
                }
                HostAudience::All => true,
                HostAudience::Caller => e.emitter.as_deref() == Some(account),
                HostAudience::Accounts(list) => list.iter().any(|a| a == account),
                HostAudience::Team(team) => self
                    .org
                    .teams
                    .get(team)
                    .is_some_and(|m| m.contains(account)),
                HostAudience::OrgMembers(org) => {
                    org == ORG_ID && role.is_some_and(|r| r >= OrgRole::Member)
                }
                HostAudience::OrgAdmins(org) => {
                    org == ORG_ID && role.is_some_and(|r| r >= OrgRole::Admin)
                }
            })
            .map(|e| (e.name.clone(), e.data.clone()))
            .collect()
    }

    /// Links `app` under `name` from now on (an owner attaching an app, or detaching one with
    /// `None`): `env::linked(name)` answers it on the next run.
    pub fn link(&mut self, name: &str, app: Option<&str>) {
        match app {
            Some(app) => self.org.links.insert(name.to_owned(), app.to_owned()),
            None => self.org.links.remove(name),
        };
    }

    /// Removes the account from the org. Org and team events emitted so far stay with the accounts
    /// that were in the audience when it changed; later ones no longer reach `account`.
    pub fn remove_member(&mut self, account: &str) {
        let org = self.org.clone();
        for e in self.events.iter_mut().filter(|e| e.frozen.is_none()) {
            let min = match &e.audience {
                HostAudience::OrgMembers(_) => OrgRole::Member,
                HostAudience::OrgAdmins(_) => OrgRole::Admin,
                HostAudience::Team(team) => {
                    e.frozen = Some(org.team_members(team));
                    continue;
                }
                _ => continue,
            };
            let reached = org
                .accounts()
                .filter(|a| org.role(a).is_some_and(|r| r >= min));
            e.frozen = Some(reached.collect());
        }
        self.org.remove(account);
    }

    /// Uploads a blob as a client would (`POST /apps/{app}/blobs`): the app holds it from
    /// now on and runs may refer to it. Returns its id (64 lowercase hex digits).
    pub fn upload_blob(&mut self, bytes: &[u8], mime: &str) -> String {
        let sha: [u8; 32] = Sha256::digest(bytes).into();
        let _prev = self.blobs.insert(
            sha,
            BlobInfo {
                size: bytes.len() as u64,
                sha256: sha.to_vec(),
                mime: mime.to_owned(),
            },
        );
        hex32(&sha)
    }

    /// How many stored values refer to blob `id` (hex): what the node's retention counts.
    #[must_use]
    pub fn blob_refs(&self, id: &str) -> usize {
        self.state
            .values()
            .map(|v| blob_refs(v).iter().filter(|r| hex32(r) == id).count())
            .sum()
    }

    /// The xcalls logged runs sent so far and the harness has not handed out yet, oldest
    /// first; the node would deliver them in this order.
    pub fn take_xcalls(&mut self) -> Vec<SentXcall> {
        std::mem::take(&mut self.outbox)
    }

    /// Delivers an xcall from app `from` (`Caller::App(from)`, kind `xcall-deliver`),
    /// after the node's checks: the method must exist, be a call or a view and allow `from`
    /// (`allow(app = ..)`), else `Forbidden`.
    ///
    /// # Errors
    ///
    /// The delivery's `Failure`.
    pub fn deliver(&mut self, from: &str, method: &str, args: Value) -> Result<Value, Failure> {
        self.deliver_with(from, None, method, args)
    }

    /// Delivers an xcall from app `from` as `account`, who granted `from` this method of the
    /// app, as a node delivers it: the caller is `Caller::Account(account)` and `env::via()`
    /// is `from`. The node's access gate for the account comes first, as for a direct call.
    ///
    /// # Errors
    ///
    /// The delivery's `Failure`.
    pub fn deliver_for(
        &mut self,
        from: &str,
        account: &str,
        method: &str,
        args: Value,
    ) -> Result<Value, Failure> {
        let person = HostCaller::Account(account.to_owned());
        self.deliver_with(from, Some(person), method, args)
    }

    /// [`TestApp::deliver_for`] as an API key: the caller is `Caller::ApiKey { key_id,
    /// account }`.
    ///
    /// # Errors
    ///
    /// The delivery's `Failure`.
    pub fn deliver_for_key(
        &mut self,
        from: &str,
        key_id: &str,
        account: &str,
        method: &str,
        args: Value,
    ) -> Result<Value, Failure> {
        let person = HostCaller::ApiKey {
            key_id: key_id.to_owned(),
            account: account.to_owned(),
        };
        self.deliver_with(from, Some(person), method, args)
    }

    fn deliver_with(
        &mut self,
        from: &str,
        person: Option<HostCaller>,
        method: &str,
        args: Value,
    ) -> Result<Value, Failure> {
        let via = person.as_ref().map(|_| from.to_owned());
        let caller = person.unwrap_or_else(|| HostCaller::App(from.to_owned()));
        let args = args_bytes(&args);
        if let Some(f) = self.gate(method, &caller, false, Some(&args)) {
            return Err(f);
        }
        self.run_with(
            InvocationKind::XcallDeliver,
            caller,
            via,
            method,
            args,
            None,
        )
    }

    /// Answers an action's HTTP requests to `host` with `handler`; a request to a
    /// host without one fails in the action (`Fetch`).
    pub fn mock_http(
        &mut self,
        host: &str,
        handler: impl Fn(&HttpRequest) -> HttpResponse + Send + Sync + 'static,
    ) {
        let _prev = self.http.insert(host.to_owned(), Arc::new(handler));
    }

    /// Answers the app's synchronous xcalls (`env::xcall_call`, `env::xcall_view`, typed
    /// clients) to `app`
    /// with `handler`; one to an app without a handler fails in the run. The target's own
    /// checks (its organization, `allow(app = ..)`) and the replay of its keys are the
    /// node's.
    pub fn mock_app(
        &mut self,
        app: &str,
        handler: impl Fn(&OtherAppCall) -> Result<Value, Value> + Send + Sync + 'static,
    ) {
        let _prev = self.apps.insert(app.to_owned(), Arc::new(handler));
    }

    /// Runs every action logged runs started so far (`start_action`, or a call of an
    /// action), oldest first, each as the caller who started it; their results.
    pub fn run_started_actions(&mut self) -> Vec<Result<Value, Failure>> {
        let started = std::mem::take(&mut self.started);
        started
            .into_iter()
            .map(|(caller, a)| self.action_as(caller, &a.id, &a.method, a.args))
            .collect()
    }

    /// Runs `method` as an action for `caller`, with key `key`: no state access,
    /// views and calls on this harness as `caller`, HTTP through `mock_http`, within the
    /// wall clock it declares. Retries are the node's.
    fn action_as(
        &mut self,
        caller: HostCaller,
        key: &str,
        method: &str,
        args: Vec<u8>,
    ) -> Result<Value, Failure> {
        let inv = Invocation {
            kind: InvocationKind::Action,
            method: method.to_owned(),
            args,
            caller: caller.clone(),
            entry_ts_ms: self.now_ms,
            id_term: 0,
            id_seq: 0,
            seed: [0; 32],
            timer: None,
            compute: None,
        };
        let budget = match self.prepared.abi.methods.get(method).map(|m| &m.kind) {
            Some(MethodKind::Action { wall_secs }) => Budget::action(*wall_secs),
            _ => Budget::action(DEFAULT_ACTION_WALL_SECS),
        };
        let (engine, prepared) = (self.engine, self.prepared.clone());
        let http = Arc::new(HarnessHttp(self.http.clone()));
        let apps = Arc::new(HarnessApps::new(self.apps.clone(), None));
        let dir = Arc::new(HarnessDir(self.org.clone()));
        let units = self.units.clone();
        // The action lends the harness to its own sub-calls while it runs.
        let blank = self.blank();
        let lent = Arc::new(std::sync::Mutex::new(std::mem::replace(self, blank)));
        let runner = Arc::new(HarnessAction {
            app: Arc::clone(&lent),
            caller,
            key: key.to_owned(),
        });
        let out = match HostCore::new(APP_ID, Arc::new(BTreeMap::new()), 0, inv, dir) {
            Ok(host) => engine.invoke(
                &prepared,
                host.with_action(runner)
                    .with_units(units)
                    .with_http(http)
                    .with_xcall_host(apps),
                budget,
            ),
            Err(e) => {
                *self = take_back(lent);
                return Err(Failure::BadOutput(e.to_string()));
            }
        };
        *self = take_back(lent);
        self.usage = out.usage;
        self.finish(true, None, out)
    }

    fn is_action(&self, method: &str) -> bool {
        self.prepared
            .abi
            .methods
            .get(method)
            .is_some_and(|m| matches!(m.kind, MethodKind::Action { .. }))
    }

    /// Log the start of action `method` as a call would: its key, queued for
    /// `run_started_actions`.
    fn start(&mut self, caller: HostCaller, method: &str, args: Vec<u8>) -> Value {
        self.seq += 1;
        self.last_entry_ms = self.now_ms;
        let id = format!("a.{TERM}.{}.0", self.seq);
        self.started.push((
            caller,
            ActionStart {
                id: id.clone(),
                method: method.to_owned(),
                args,
            },
        ));
        serde_json::json!({ "actionId": id })
    }

    /// A harness with nothing in it, standing in while an action holds the real one.
    fn blank(&self) -> Self {
        Self {
            engine: self.engine,
            prepared: self.prepared.clone(),
            state: BTreeMap::new(),
            org: self.org.clone(),
            now_ms: self.now_ms,
            last_entry_ms: self.last_entry_ms,
            seed: 0,
            draws: 0,
            seq: 0,
            last_tick: BTreeMap::new(),
            events: Vec::new(),
            usage: Usage::default(),
            units: UnitMeter::default(),
            blobs: BTreeMap::new(),
            outbox: Vec::new(),
            started: Vec::new(),
            forwarding: None,
            next_action: 0,
            http: BTreeMap::new(),
            apps: BTreeMap::new(),
            in_action: false,
            files: bytes_closed(),
            stream: Vec::new(),
        }
    }

    /// The totals the app's actions reported with `env::usage`, by unit.
    #[must_use]
    pub fn reported_usage(&self) -> BTreeMap<String, u64> {
        self.units.totals()
    }

    /// Bytes egress is OFF by default, as on a node: call `set_bytes_egress(true)` to read bytes as a non-member.
    /// Off, `files::open` answers `EGRESS_OFF` and a non-member's stream and a public view are `404`.
    pub fn set_bytes_egress(&mut self, on: bool) {
        self.files.set_egress(on);
    }

    /// Whether the node serves `caller` a stream only with bytes egress open: it is no owner or
    /// member of the org (a guest, a visitor, the public, an API key of a guest).
    fn streams_need_egress(&self, caller: &HostCaller) -> bool {
        let (HostCaller::Account(a) | HostCaller::ApiKey { account: a, .. }) = caller else {
            return true;
        };
        !self.org.role(a).is_some_and(|r| r >= OrgRole::Member)
    }

    /// The parts the last call streamed (`app::stream`); empty otherwise. The node's sparse-stream
    /// bound (`STREAM_TOO_SPARSE`) is not applied: the testing guide lists every limit not modelled.
    #[must_use]
    pub fn last_stream(&self) -> &[StreamPart] {
        &self.stream
    }

    /// The bytes a node would send for [`Self::last_stream`]: each part's range, in order.
    /// None when the last run did not stream. The node's sparse-answer bound is not applied.
    #[must_use]
    pub fn last_stream_bytes(&self) -> Option<Vec<u8>> {
        if self.stream.is_empty() {
            return None;
        }
        self.stream.iter().try_fold(Vec::new(), |mut all, part| {
            let file = self.file(&part.file)?;
            let range = part.range.as_ref().map_or(0..file.len(), |r| {
                usize::try_from(r.start).unwrap_or(usize::MAX)
                    ..usize::try_from(r.end).unwrap_or(usize::MAX)
            });
            all.extend_from_slice(file.get(range)?);
            Some(all)
        })
    }

    /// The usage of the last invocation.
    #[must_use]
    pub fn last_usage(&self) -> Usage {
        self.usage
    }

    /// Puts a file in the app's store, as if a committed run had made it; returns its id.
    #[must_use]
    pub fn add_file(&self, bytes: &[u8]) -> BlobRef {
        BlobRef::parse(&self.files.insert(bytes)).expect("a file id is a blob id")
    }

    /// [`Self::add_file`] as a file `uploader` uploaded.
    #[must_use]
    pub fn add_file_by(&self, bytes: &[u8], uploader: &str) -> BlobRef {
        BlobRef::parse(&self.files.insert_by(bytes, uploader)).expect("a file id is a blob id")
    }

    /// Puts a file in the store as the output of a done compute run: the only kind of file
    /// `compute::publish` accepts.
    #[must_use]
    pub fn add_run_output(&self, bytes: &[u8]) -> BlobRef {
        let id = self.add_file(bytes);
        self.files.mark_output(&id.id());
        id
    }

    /// Plays a release whose manifest declares `files.grants = "export"`: from then on
    /// `files::grant_export` answers a grant (`grant.<holder>.<id>.<ttl>` here, the holder
    /// `account:<id>` or `key:<id>` as on a node) instead of refusing.
    pub fn grant_exports(&self) {
        self.files.grant_exports();
    }

    /// `env::xcall_with_bytes` to app `target` passes the node's checks (same organization, named
    /// by the release's `uses`, egress rule); without it every target is refused.
    pub fn send_bytes_to(&self, target: &str) {
        self.files.send_to(target);
    }

    /// The content of a file the app holds.
    #[must_use]
    pub fn file(&self, id: &BlobRef) -> Option<Vec<u8>> {
        self.files.get(&id.id())
    }

    /// The state as deterministic CBOR (RFC 8949 4.2.1): a map of stored key (generation
    /// prefix included) to value, both byte strings, ordered by their encoded bytes.
    ///
    /// # Panics
    ///
    /// Never in practice: encoding byte strings cannot fail.
    #[must_use]
    pub fn export_state(&self) -> Vec<u8> {
        let map = self
            .state
            .iter()
            .map(|(k, v)| {
                (
                    calimero_cbor::Value::Bytes(k.clone()),
                    calimero_cbor::Value::Bytes(v.clone()),
                )
            })
            .collect();
        // SAFETY: a map of byte strings always encodes; the encoder sorts it by encoded keys.
        calimero_cbor::to_vec(&calimero_cbor::Value::Map(map)).expect("encode state")
    }

    fn next_seed(&mut self) -> [u8; 32] {
        self.draws += 1;
        let mut x = self.seed ^ self.draws.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut out = [0_u8; 32];
        for chunk in out.chunks_mut(8) {
            x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = x;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            chunk.copy_from_slice(&(z ^ (z >> 31)).to_le_bytes());
        }
        out
    }

    fn run(
        &mut self,
        kind: InvocationKind,
        caller: HostCaller,
        method: &str,
        args: Vec<u8>,
        timer: Option<TimerCtx>,
    ) -> Result<Value, Failure> {
        self.run_with(kind, caller, None, method, args, timer)
    }

    fn run_with(
        &mut self,
        kind: InvocationKind,
        caller: HostCaller,
        via: Option<String>,
        method: &str,
        args: Vec<u8>,
        timer: Option<TimerCtx>,
    ) -> Result<Value, Failure> {
        let forward = forwarded(&caller);
        let is_view = kind == InvocationKind::View;
        let (seq_before, entry_before) = (self.seq, self.last_entry_ms);
        if !is_view {
            self.seq += 1;
        }
        let entry_ts_ms = if is_view {
            self.last_entry_ms
        } else {
            self.now_ms
        };
        let emitter = match &caller {
            HostCaller::Account(a) | HostCaller::ApiKey { account: a, .. } => Some(a.clone()),
            _ => None,
        };
        let entry_args = args.clone();
        let inv = Invocation {
            kind,
            method: method.to_owned(),
            args,
            caller: caller.clone(),
            entry_ts_ms,
            id_term: TERM,
            id_seq: self.seq,
            seed: self.next_seed(),
            timer,
            compute: None,
        };
        let state = Arc::new(self.state.clone());
        let search = Arc::new(HarnessSearch::new(
            Arc::clone(&state),
            self.prepared.abi.search.clone(),
        ));
        let host = HostCore::new(
            APP_ID,
            state,
            self.seq,
            inv,
            Arc::new(HarnessDir(self.org.clone())),
        )
        .and_then(|h| h.with_via(via))
        // SAFETY: the harness builds timer slots exactly for timer invocations, and a
        // via only for a person's delivery.
        .expect("harness builds valid invocations")
        .with_blobs(Arc::new(HarnessBlobs(self.blobs.clone())))
        .with_mac_key(MAC_KEY)
        .with_search(search)
        .with_xcall_host(Arc::new(HarnessApps::new(self.apps.clone(), forward.clone())))
        .with_http(Arc::new(HarnessHttp(self.http.clone())))
        .with_files(Arc::new(self.files.clone()));
        let budget = if is_view {
            Budget::view()
        } else {
            Budget::call()
        };
        let mut out = self.engine.invoke(&self.prepared, host, budget);
        if !is_view {
            let ids = EntryIds {
                ts_ms: entry_ts_ms,
                base_index: seq_before,
                id_term: TERM,
                id_seq: self.seq,
            };
            out = entry_checked(kind, method, &entry_args, &caller, timer, ids, out);
        }
        self.usage = out.usage;
        self.stream = std::mem::take(&mut out.stream)
            .into_iter()
            .map(|p| StreamPart {
                // SAFETY: the harness's file ids are hex SHA-256s, which are blob ids.
                file: BlobRef::parse(&p.id).expect("a file id is a blob id"),
                range: p.range.map(|(start, end)| start..end),
            })
            .collect();
        if matches!(
            out.status,
            Status::Trap {
                kind: TrapKind::Timeout | TrapKind::Unavailable,
                ..
            }
        ) {
            // A timeout is not logged: it consumes no `id_seq` and moves no entry time.
            self.seq = seq_before;
            self.last_entry_ms = entry_before;
        } else if !is_view {
            self.last_entry_ms = self.now_ms;
        }
        if out.status == Status::Ok && !is_view {
            self.started
                .extend(out.actions.iter().cloned().map(|a| (caller.clone(), a)));
        }
        self.forwarding = forward;
        let answer = self.finish(is_view, emitter, out);
        self.forwarding = None;
        answer
    }

    fn finish(
        &mut self,
        is_view: bool,
        emitter: Option<String>,
        out: Outcome,
    ) -> Result<Value, Failure> {
        match out.status {
            Status::Ok => {
                let result = if out.result.is_empty() {
                    Value::Null
                } else {
                    serde_json::from_slice(&out.result)
                        .map_err(|e| Failure::BadOutput(format!("result is not JSON: {e}")))?
                };
                let mut events = Vec::new();
                for e in out.events {
                    let data = serde_json::from_slice(&e.data).map_err(|err| {
                        Failure::BadOutput(format!("event {} data is not JSON: {err}", e.name))
                    })?;
                    events.push((e, data));
                }
                let mut sent = Vec::new();
                for x in out.xcalls {
                    let args = serde_json::from_slice(&x.args).map_err(|e| {
                        Failure::BadOutput(format!("xcall {} args are not JSON: {e}", x.method))
                    })?;
                    sent.push(SentXcall {
                        app: x.app,
                        method: x.method,
                        args,
                        refs: x.refs,
                        on_behalf_of: self.forwarding.as_ref().map(sdk_caller),
                    });
                }
                if !is_view {
                    self.outbox.extend(sent);
                    self.files.apply(&out.new_files);
                    for p in &out.published {
                        let _id = self.upload_blob(&p.bytes, "");
                    }
                    for w in out.diff {
                        match w.value {
                            Some(v) => self.state.insert(w.key, v),
                            None => self.state.remove(&w.key),
                        };
                    }
                    for (e, data) in events {
                        self.events.push(Logged {
                            name: e.name,
                            data,
                            audience: e.audience,
                            emitter: emitter.clone(),
                            frozen: None,
                        });
                    }
                }
                Ok(result)
            }
            Status::AppError { code, message } => Err(Failure::App {
                code,
                fields: serde_json::from_str(&message).unwrap_or(Value::String(message)),
            }),
            Status::Trap { kind, .. } => Err(Failure::Trap(kind)),
        }
    }

    /// The checks a node makes before `handle`, with its codes (Rulings 32, 35). First the
    /// platform's access gate: the harness app is an org app, so an account the org does not
    /// hold (never in it, or removed) is `404 NOT_FOUND`, and every anonymous caller is
    /// `401 UNAUTHENTICATED`, whatever the method's `public` flag (on a node no access grant
    /// admits a caller without an account); a visitor through a public link reaches only
    /// `#[app::public]` methods (`403 FORBIDDEN` for any other). Then the ABI's, as the node makes them: a method
    /// the ABI does not name (or a reserved `__` name) `UnknownMethod`, `init` and timers
    /// `WrongKind`, a `confirm` method as a view `ConfirmNotAView`, any other non-view as a
    /// view `NotAView`, `Forbidden` for System without `allowSystem`, `ConfirmRequired`.
    /// It also drops the last call's stream, so every call starts without one.
    fn gate(
        &mut self,
        method: &str,
        caller: &HostCaller,
        confirmed: bool,
        call_args: Option<&[u8]>,
    ) -> Option<Failure> {
        self.stream.clear();
        let view = call_args.is_none();
        if let HostCaller::Account(a) | HostCaller::ApiKey { account: a, .. } = caller {
            if self.org.role(a).is_none() {
                return Some(Failure::Refused {
                    status: 404,
                    code: "NOT_FOUND".to_owned(),
                });
            }
        }
        if matches!(caller, HostCaller::Public) {
            let public_view =
                view && (self.prepared.abi.methods.get(method)).is_some_and(|m| m.public_view);
            let (status, code) = match (public_view, self.files.bytes_readable().unwrap_or(false)) {
                (true, true) => (0, ""),
                (true, false) => (404, "NOT_FOUND"),
                (false, _) => (401, "UNAUTHENTICATED"),
            };
            if status != 0 {
                return Some(Failure::Refused {
                    status,
                    code: code.to_owned(),
                });
            }
        }
        // A call's arguments over the node's cap are refused before anything runs.
        if call_args.is_some_and(|a| a.len() > MAX_ARGS_BYTES) {
            return Some(Failure::Refused {
                status: 413,
                code: "ARGS_TOO_LARGE".to_owned(),
            });
        }
        // The node's ABI checks (`node::abi_check`), in its order and with its codes.
        let refuse = |code: &str| {
            Some(Failure::App {
                code: code.to_owned(),
                fields: Value::Object(serde_json::Map::new()),
            })
        };
        let Some(m) = self
            .prepared
            .abi
            .methods
            .get(method)
            .filter(|_| !method.starts_with(RESERVED_PREFIX))
        else {
            return refuse("UnknownMethod");
        };
        let starts_action = matches!(m.kind, MethodKind::Action { .. }) && !view && !self.in_action;
        if (!matches!(m.kind, MethodKind::Call | MethodKind::View) && !starts_action)
            || m.compute_result
        {
            return refuse("WrongKind");
        }
        if m.action_only && !self.in_action {
            return refuse("Forbidden");
        }
        if view && m.confirm {
            return refuse("ConfirmNotAView");
        }
        if view && m.kind != MethodKind::View {
            return refuse("NotAView");
        }
        match caller {
            HostCaller::System if !m.allow_system => refuse("Forbidden"),
            HostCaller::App(app) if !m.allows_app(app) => refuse("Forbidden"),
            // A visitor through a public link reaches only `#[app::public]` methods: the
            // node answers `403` before anything runs.
            HostCaller::Visitor { .. } if !m.public => Some(Failure::Refused {
                status: 403,
                code: "FORBIDDEN".to_owned(),
            }),
            _ if m.confirm && !view && !confirmed => Some(Failure::ConfirmRequired),
            _ => None,
        }
    }

    /// The stored key of a key the app wrote, for tests that read state directly.
    #[must_use]
    pub fn stored_key(key: &[u8]) -> Vec<u8> {
        host_key(calimero_app_host::GENERATION, key)
    }
}

/// The harness back from an action's runner, which dropped its handle when the run ended.
fn take_back(lent: Arc<std::sync::Mutex<TestApp>>) -> TestApp {
    match Arc::try_unwrap(lent) {
        Ok(m) => m
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        // SAFETY: the engine drops the store, and with it the runner's handle, before
        // `invoke` returns; nothing else holds one.
        Err(_) => panic!("harness: an action's runner outlived its run"),
    }
}

/// An invocation as one caller: `t.as_("bob").call("book", args)`.
pub struct As<'a> {
    app: &'a mut TestApp,
    caller: HostCaller,
    confirmed: bool,
}

impl As<'_> {
    /// Marks the caller as having passed the step-up confirmation.
    #[must_use]
    pub fn confirmed(mut self) -> Self {
        self.confirmed = true;
        self
    }

    /// Runs a call and logs it.
    ///
    /// # Errors
    ///
    /// The call's `Failure`.
    pub fn call(&mut self, method: &str, args: Value) -> Result<Value, Failure> {
        let args = args_bytes(&args);
        if let Some(f) = self
            .app
            .gate(method, &self.caller, self.confirmed, Some(&args))
        {
            return Err(f);
        }
        // A call of an action starts it, as on a node: logged, run later.
        if self.app.is_action(method) {
            return Ok(self.app.start(self.caller.clone(), method, args));
        }
        self.app.run(
            InvocationKind::Call,
            self.caller.clone(),
            method,
            args,
            None,
        )
    }

    /// [`As::call`] with a byte body that `files::body()` answers in this call only, refused as a node refuses.
    /// The file stays only if the call applies and state refers to it.
    ///
    /// # Errors
    ///
    /// The refusal, or the call's `Failure`.
    pub fn call_with_body(
        &mut self,
        method: &str,
        args: Value,
        body: &[u8],
    ) -> Result<Value, Failure> {
        // The refusals below come before the gate, which clears it for the rest.
        self.app.stream.clear();
        let refuse = |status, code: &str| Err(refused(status, code));
        if body.len() > MAX_BODY_BYTES {
            return refuse(413, "TOO_LARGE");
        }
        let args = args_bytes(&args);
        // The args ride in a base64url header on the node, which reads it before judging the caller.
        if (args.len() * 4).div_ceil(3) > MAX_ARGS_HEADER_BYTES {
            return refuse(400, "BAD_ARGS_HEADER");
        }
        let gated = self
            .app
            .gate(method, &self.caller, self.confirmed, Some(&args));
        // The node judges who calls before whether the method takes a body.
        if let Some(refusal @ Failure::Refused { .. }) = gated.clone() {
            return Err(refusal);
        }
        if !(self.app.prepared.abi.methods.get(method)).is_some_and(|m| m.accepts_body) {
            return refuse(400, "NO_BODY_EXPECTED");
        }
        if let Some(failure) = gated {
            return Err(failure);
        }
        let (HostCaller::Account(uploader)
        | HostCaller::ApiKey {
            account: uploader, ..
        }) = &self.caller
        else {
            return refuse(403, "FORBIDDEN");
        };
        let id = hex32(&Sha256::digest(body).into());
        let held = self.app.files.get(&id).is_some();
        if !held {
            let _id = self.app.files.insert_by(body, uploader);
        }
        self.app.files.set_body(Some(&id));
        let out = self.app.run(
            InvocationKind::Call,
            self.caller.clone(),
            method,
            args,
            None,
        );
        self.app.files.set_body(None);
        if !held && self.app.blob_refs(&id) == 0 {
            self.app.files.remove(&id);
        }
        out
    }

    /// Starts `method` as an action and runs it at once (`t.as_("bob")
    /// .action("enrich_company", args)`), as this caller; its result.
    ///
    /// # Errors
    ///
    /// The node's refusals before it starts, or the action's `Failure`.
    pub fn action(&mut self, method: &str, args: Value) -> Result<Value, Failure> {
        let args = args_bytes(&args);
        if let Some(f) = self.app.gate(method, &self.caller, false, Some(&args)) {
            return Err(f);
        }
        if !self.app.is_action(method) {
            return Err(Failure::App {
                code: "WrongKind".to_owned(),
                fields: Value::Object(serde_json::Map::new()),
            });
        }
        self.app.next_action += 1;
        let key = format!("a.harness.{}", self.app.next_action);
        self.app.action_as(self.caller.clone(), &key, method, args)
    }

    /// Runs a view: nothing is logged and nothing written.
    ///
    /// # Errors
    ///
    /// The view's `Failure`.
    pub fn view(&mut self, method: &str, args: Value) -> Result<Value, Failure> {
        if let Some(f) = self.app.gate(method, &self.caller, self.confirmed, None) {
            return Err(f);
        }
        let out = self.app.run(
            InvocationKind::View,
            self.caller.clone(),
            method,
            args_bytes(&args),
            None,
        );
        self.served(out)
    }

    /// What the node's egress and public-route checks leave of a view's answer: a stream to a
    /// non-member needs egress open (`404`), a public view's JSON value is capped (`413`).
    fn served(&mut self, out: Result<Value, Failure>) -> Result<Value, Failure> {
        let Ok(value) = &out else { return out };
        if self.app.stream.is_empty() {
            let public = matches!(self.caller, HostCaller::Public);
            let over = serde_json::to_vec(value).map_or(0, |v| v.len()) > MAX_PUBLIC_VALUE_BYTES;
            return if public && over {
                Err(refused(413, "TOO_LARGE"))
            } else {
                out
            };
        }
        if self.app.streams_need_egress(&self.caller)
            && !self.app.files.bytes_readable().unwrap_or(false)
        {
            self.app.stream.clear();
            return Err(refused(404, "NOT_FOUND"));
        }
        out
    }
}

fn refused(status: u16, code: &str) -> Failure {
    Failure::Refused {
        status,
        code: code.to_owned(),
    }
}

fn args_bytes(args: &Value) -> Vec<u8> {
    if args.is_null() {
        return b"{}".to_vec();
    }
    // SAFETY: a `Value` always serializes.
    serde_json::to_vec(args).expect("serialize args")
}
