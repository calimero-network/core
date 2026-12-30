//! The node's two wasmtime engines and the components prepared on them.
//!
//! Spec: [Engine and host](https://calimero-network.github.io/core/protocol/execution/#engine-and-host)
//!
//! [`Engines`] owns the engine every component app runs on, the engine a
//! release's compute components are prepared on, the prepared components by
//! bundle hash and the one-prepare-per-bundle locks. Each lock is private and
//! each operation takes it for one step. Which bundles are live and where a
//! bundle's bytes come from need the system state and the app groups, so those
//! stay [`Node`](super::Node) methods (`prepared_for`, `prepare_now`,
//! `live_bundles`, `sweep_component_cache`), which call in here.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use calimero_app_engine_wasmtime::{CacheSweep, WasmtimeEngine};
use calimero_app_host::{Engine as _, Prepared};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tracing::info;

use super::component::BAD_BUNDLE;
use crate::error::ApiError;

/// The most runs of a method in a row that go straight off the async workers.
const MAX_SKIPPED_ATTEMPTS: u32 = 1024;
/// How many components compile at once for the apps asked for, in the order asked. Two: more would
/// share the cores and end together, and one slow to compile leaves the others a place.
const COMPILES_AT_ONCE: usize = 2;

/// A method whose latest attempts on an async worker were cut.
#[derive(Default)]
struct Cuts {
    /// How many runs its latest cut sent off the workers; the next cut sends twice as many.
    sent: u32,
    /// How many of those are still to come.
    left: u32,
}

/// An app's methods whose latest attempts were cut, on the bundle it ran then.
#[derive(Default)]
struct AppCuts {
    bundle: String,
    methods: HashMap<String, Cuts>,
}

/// One bundle being prepared.
#[derive(Default)]
pub(super) struct Flight {
    one_at_a_time: tokio::sync::Mutex<()>,
    /// Told when a request asks for the bundle.
    asked: Notify,
}

/// The engines and what is prepared on them.
pub(crate) struct Engines {
    /// Runs the apps whose bundle is a `calimero:app` component (one wasmtime
    /// engine for all of them); compiled artifacts cached under
    /// `<data_dir>/components`, each with a MAC under a key derived from K_c, checked before
    /// one is loaded.
    app: Arc<WasmtimeEngine>,
    /// Prepares a release's compute components at install; no run ever goes through it.
    compute: Arc<WasmtimeEngine>,
    /// Prepared components per bundle hash.
    prepared: Mutex<HashMap<String, Prepared>>,
    /// One lock per bundle being prepared, so concurrent first uses wait for one
    /// prepare instead of each compiling it.
    preparing: Mutex<HashMap<String, Arc<Flight>>>,
    /// The places of [`COMPILES_AT_ONCE`].
    compiling: Arc<Semaphore>,
    /// The one place of [`COMPILES_AT_ONCE`] that work no request waits for may take.
    behind: Arc<Semaphore>,
    /// Per app, the attempts cut lately ([`Self::may_attempt`]).
    cuts: Mutex<HashMap<String, AppCuts>>,
    /// How many times this node ran the engine's `prepare` (feature `testing`).
    #[cfg(feature = "testing")]
    prepares: std::sync::atomic::AtomicU64,
}

impl Engines {
    pub(super) fn new(app: Arc<WasmtimeEngine>, compute: Arc<WasmtimeEngine>) -> Self {
        Self {
            app,
            compute,
            prepared: Mutex::new(HashMap::new()),
            preparing: Mutex::new(HashMap::new()),
            compiling: Arc::new(Semaphore::new(COMPILES_AT_ONCE)),
            behind: Arc::new(Semaphore::new(1)),
            cuts: Mutex::default(),
            #[cfg(feature = "testing")]
            prepares: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// The engine every component app runs on.
    pub(super) fn app(&self) -> &WasmtimeEngine {
        &self.app
    }

    /// [`Self::app`], to move onto another thread.
    pub(super) fn app_arc(&self) -> Arc<WasmtimeEngine> {
        Arc::clone(&self.app)
    }

    /// The engine a release's compute components are prepared on.
    pub(super) fn compute(&self) -> &WasmtimeEngine {
        &self.compute
    }

    /// [`Self::compute`], to move onto another thread.
    pub(super) fn compute_arc(&self) -> Arc<WasmtimeEngine> {
        Arc::clone(&self.compute)
    }

    /// The prepared component of `bundle`, if this node keeps one.
    pub(super) fn cached(&self, bundle: &str) -> Option<Prepared> {
        self.prepared
            .lock()
            .ok()
            .and_then(|m| m.get(bundle).cloned())
    }

    /// The prepared component of `bundle`, else what `prepare` answers.
    ///
    /// Single-flight per bundle: concurrent first uses wait for one
    /// prepare and then read its result, instead of each compiling the component.
    /// Unless `asked` for by a request, `prepare` gets the flight to compile behind them with
    /// ([`Self::prepare`]).
    pub(super) async fn prepared_or<F>(
        &self,
        bundle: &str,
        asked: bool,
        prepare: impl FnOnce(Option<Arc<Flight>>) -> F,
    ) -> Result<Prepared, ApiError>
    where
        F: Future<Output = Result<Prepared, ApiError>>,
    {
        if let Some(p) = self.cached(bundle) {
            return Ok(p);
        }
        let flight = {
            let mut preparing = self
                .preparing
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(preparing.entry(bundle.to_owned()).or_default())
        };
        if asked {
            flight.asked.notify_one();
        }
        let _one_at_a_time = flight.one_at_a_time.lock().await;
        let result = match self.cached(bundle) {
            Some(p) => Ok(p),
            None => prepare((!asked).then(|| Arc::clone(&flight))).await,
        };
        // The last holder of the flight drops its entry (the map's reference and this
        // one are all that is left); a failed prepare lets the next waiter try again.
        if let Ok(mut preparing) = self.preparing.lock() {
            if preparing
                .get(bundle)
                .is_some_and(|f| Arc::strong_count(f) <= 2)
            {
                let _done = preparing.remove(bundle);
            }
        }
        result
    }

    /// Keep `prepared` for `bundle`, and drop what no bundle in `live` uses.
    pub(super) fn keep(&self, bundle: &str, prepared: Prepared, live: &HashSet<String>) {
        if let Ok(mut m) = self.prepared.lock() {
            m.retain(|hash, _| live.contains(hash));
            let _prev = m.insert(bundle.to_owned(), prepared);
            self.cuts().retain(|_, app| m.contains_key(&app.bundle));
        }
    }

    /// Forgets the attempts of every app but those `hosted` here, which is asked without the
    /// lock: it may wait for the disk, and every write takes the lock on its async worker.
    pub(super) fn keep_cuts_of(&self, hosted: impl Fn(&str) -> bool) {
        let mut left: Vec<String> = self.cuts().keys().cloned().collect();
        left.retain(|app| !hosted(app));
        let mut cuts = self.cuts();
        for app in &left {
            let _cuts = cuts.remove(app);
        }
    }

    /// Whether the attempts of `app` cut here are remembered (feature `testing`).
    #[cfg(feature = "testing")]
    pub(super) fn remembers_cuts_of(&self, app: &str) -> bool {
        self.cuts().contains_key(app)
    }

    /// Whether this run of `app`'s `method` is attempted on the async worker, or goes straight off it
    /// because its latest attempt was cut. Each cut in a row doubles how many runs go
    /// straight off, up to [`MAX_SKIPPED_ATTEMPTS`]; then one is attempted again.
    pub(super) fn may_attempt(&self, app: &str, bundle: &str, method: &str) -> bool {
        let mut cuts = self.cuts();
        let known = cuts.get_mut(app).filter(|a| a.bundle == bundle);
        let Some(cut) = known.and_then(|a| a.methods.get_mut(method)) else {
            return true;
        };
        let skipped = cut.left > 0;
        cut.left = cut.left.saturating_sub(1);
        !skipped
    }

    /// Note how an attempt ended: a `light` one clears its method's cuts. Kept for one bundle
    /// an app, by methods of its ABI, so the apps here and their ABIs bound what is remembered.
    pub(super) fn attempted(&self, app: &str, bundle: &str, method: &str, light: bool) {
        if light {
            if let Some(known) = self.cuts().get_mut(app) {
                let _cleared = known.methods.remove(method);
            }
            return;
        }
        let Ok(prepared) = self.prepared.lock() else {
            return;
        };
        if prepared.contains_key(bundle) {
            let mut cuts = self.cuts();
            let known = cuts.entry(app.to_owned()).or_default();
            if known.bundle != bundle {
                *known = AppCuts {
                    bundle: bundle.to_owned(),
                    ..AppCuts::default()
                };
            }
            let cut = known.methods.entry(method.to_owned()).or_default();
            cut.sent = cut.sent.saturating_mul(2).clamp(1, MAX_SKIPPED_ATTEMPTS);
            cut.left = cut.sent;
        }
    }

    /// Taken after `prepared` when both are held.
    fn cuts(&self) -> MutexGuard<'_, HashMap<String, AppCuts>> {
        self.cuts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run the app engine's `prepare` on `component` (validation, ABI, compilation),
    /// off the async workers. One the disk cache does not hold waits for its turn to compile.
    /// With `behind`, that turn comes after the requests' ([`Self::turn`]).
    /// `422 BAD_BUNDLE` when the engine refuses it.
    pub(super) async fn prepare(
        &self,
        hash: &str,
        component: Vec<u8>,
        behind: Option<&Flight>,
    ) -> Result<Prepared, ApiError> {
        #[cfg(feature = "testing")]
        let _n = self
            .prepares
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let failed = |e: tokio::task::JoinError| ApiError::internal(&e.to_string());
        let (wasm, of) = (Arc::clone(&self.app), hash.to_owned());
        let cached = tokio::task::spawn_blocking(move || wasm.is_cached(&of));
        let turn = if cached.await.map_err(failed)? {
            None
        } else {
            let asked = Instant::now();
            Some((self.turn(behind).await?, asked.elapsed()))
        };
        let (wasm, hash) = (Arc::clone(&self.app), hash.to_owned());
        let prepared = tokio::task::spawn_blocking(move || {
            let started = Instant::now();
            let prepared = wasm.prepare(&hash, &component);
            // The turn is held until here, though its caller may be gone.
            if let Some((_turn, waited)) = turn {
                let (waited_ms, took_ms) = (waited.as_millis(), started.elapsed().as_millis());
                info!(component = %hash, waited_ms, took_ms, "compiled a component");
            }
            prepared
        });
        (prepared.await.map_err(failed)?)
            .map_err(|e| ApiError::new(422, BAD_BUNDLE, &e.to_string()))
    }

    /// A place to compile. Work `behind` the requests first waits for the one place such work may
    /// take, until a request asks for the same bundle.
    async fn turn(
        &self,
        behind: Option<&Flight>,
    ) -> Result<(OwnedSemaphorePermit, Option<OwnedSemaphorePermit>), ApiError> {
        let closed = |e: tokio::sync::AcquireError| ApiError::internal(&e.to_string());
        let behind = match behind {
            None => None,
            Some(flight) => tokio::select! {
                biased;
                () = flight.asked.notified() => None,
                turn = Arc::clone(&self.behind).acquire_owned() => Some(turn.map_err(closed)?),
            },
        };
        let turn = Arc::clone(&self.compiling).acquire_owned().await;
        Ok((turn.map_err(closed)?, behind))
    }

    /// Delete the compiled artifacts of bundles neither in `live` nor kept
    /// prepared here ([`WasmtimeEngine::sweep_cache`]). Blocking file work.
    pub(super) fn sweep(&self, mut live: HashSet<String>) -> CacheSweep {
        if let Ok(prepared) = self.prepared.lock() {
            live.extend(prepared.keys().cloned());
        }
        self.app.sweep_cache(|component| live.contains(component))
    }

    /// Whether `bundle`'s component is prepared and kept here. Tests only.
    #[cfg(feature = "testing")]
    pub(super) fn is_prepared(&self, bundle: &str) -> bool {
        self.cached(bundle).is_some()
    }

    /// How many times this node ran the engine's `prepare`. Tests only.
    #[cfg(feature = "testing")]
    pub(super) fn prepares(&self) -> u64 {
        self.prepares.load(std::sync::atomic::Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engines() -> (Engines, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let app = WasmtimeEngine::new(dir.path().join("components"), &[1; 32]).unwrap();
        let compute = WasmtimeEngine::for_compute().unwrap();
        (Engines::new(Arc::new(app), Arc::new(compute)), dir)
    }

    fn keep(engines: &Engines, bundle: &str, live: &[&str]) {
        let prepared = Prepared {
            hash: bundle.to_owned(),
            abi: Default::default(),
            inner: Arc::new(()),
        };
        let live = live.iter().map(|b| (*b).to_owned()).collect();
        engines.keep(bundle, prepared, &live);
    }

    /// How many runs of `app`'s `heavy` in a row go straight off the workers.
    fn skipped(engines: &Engines, app: &str) -> u32 {
        let mut n = 0;
        while !engines.may_attempt(app, "b", "heavy") {
            n += 1;
        }
        n
    }

    #[test]
    fn each_cut_in_a_row_doubles_the_runs_sent_off_and_a_light_attempt_clears_them() {
        let (engines, _dir) = engines();
        keep(&engines, "b", &["b"]);
        assert_eq!(skipped(&engines, "a"), 0, "a method starts with an attempt");
        for expected in [1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 1024] {
            engines.attempted("a", "b", "heavy", false);
            assert!(
                engines.may_attempt("a", "b", "light"),
                "only the method cut"
            );
            assert_eq!(skipped(&engines, "other"), 0, "only the app cut");
            assert_eq!(skipped(&engines, "a"), expected);
        }
        engines.attempted("a", "b", "heavy", true);
        assert_eq!(skipped(&engines, "a"), 0);
        engines.attempted("a", "b", "heavy", false);
        assert_eq!(skipped(&engines, "a"), 1, "counted afresh");
    }

    #[test]
    fn compiles_no_request_waits_for_leave_a_place_and_one_asked_for_goes_ahead() {
        use futures_util::FutureExt as _;
        let (engines, _dir) = engines();
        let (first, second) = (Flight::default(), Flight::default());
        let ticked = engines.turn(Some(&first)).now_or_never().unwrap().unwrap();
        let mut waiting = Box::pin(engines.turn(Some(&second)));
        assert!(waiting.as_mut().now_or_never().is_none(), "one at a time");
        let request = engines.turn(None).now_or_never().expect("a place is left");
        second.asked.notify_one();
        assert!(waiting.as_mut().now_or_never().is_none(), "both are taken");
        drop(request);
        let _asked = waiting.now_or_never().expect("no longer behind").unwrap();
        drop(ticked);
    }

    #[tokio::test]
    async fn a_request_for_a_bundle_prepared_behind_the_requests_says_it_is_asked_for() {
        let (engines, _dir) = engines();
        let refused = || Err(ApiError::internal("not prepared"));
        let ticked = engines.prepared_or("b", false, |flight| async move {
            flight.unwrap().asked.notified().await;
            refused()
        });
        let request = engines.prepared_or("b", true, |flight| async move {
            assert!(flight.is_none(), "a request compiles behind no one");
            refused()
        });
        let both = async { tokio::join!(ticked, request) };
        let told = tokio::time::timeout(std::time::Duration::from_secs(10), both).await;
        assert!(told.is_ok(), "the prepare was not told");
    }

    /// Which apps are hosted is read from the system group's state, which waits while an apply
    /// commits behind another write's fsync: a write must not wait with it on its worker.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn asking_which_apps_are_hosted_behind_the_disk_leaves_the_worker_free() {
        let (engines, _dir) = engines();
        keep(&engines, "b", &["b"]);
        engines.attempted("a", "b", "heavy", false);
        let engines = Arc::new(engines);
        let (asked, was_asked) = std::sync::mpsc::channel();
        let (disk, healed) = std::sync::mpsc::channel::<()>();
        let pass = {
            let engines = Arc::clone(&engines);
            std::thread::spawn(move || {
                engines.keep_cuts_of(|_| {
                    asked.send(()).unwrap();
                    let _healed = healed.recv();
                    false
                });
            })
        };
        was_asked.recv().unwrap();
        let (ran, has_run) = std::sync::mpsc::channel();
        let write = {
            let engines = Arc::clone(&engines);
            tokio::spawn(async move { ran.send(engines.may_attempt("a", "b", "heavy")) })
        };
        // This thread waits, not the runtime, whose only worker may be blocked.
        let attempted = has_run.recv_timeout(std::time::Duration::from_secs(5));
        drop(disk);
        pass.join().unwrap();
        write.await.unwrap().unwrap();
        assert_eq!(attempted, Ok(false), "the write waited for the disk");
        assert!(engines.cuts().is_empty(), "the app that left is forgotten");
    }

    #[test]
    fn cuts_are_kept_for_the_bundle_an_app_runs_and_go_with_either() {
        let (engines, _dir) = engines();
        engines.attempted("a", "b", "heavy", false);
        assert!(engines.cuts().is_empty(), "not a prepared bundle");
        keep(&engines, "b", &["b"]);
        keep(&engines, "next", &["b", "next"]);
        engines.attempted("a", "b", "heavy", false);
        engines.attempted("gone", "b", "heavy", false);
        engines.keep_cuts_of(|app| app == "a");
        assert_eq!(engines.cuts().len(), 1, "an app that left this node");

        assert!(engines.may_attempt("a", "next", "heavy"), "another bundle");
        engines.attempted("a", "next", "other", false);
        assert_eq!(engines.cuts()["a"].methods.len(), 1, "one bundle an app");
        keep(&engines, "b", &["b"]);
        assert!(engines.cuts().is_empty(), "its bundle left");
    }
}
