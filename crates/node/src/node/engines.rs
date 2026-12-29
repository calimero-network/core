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

use calimero_app_engine_wasmtime::{CacheSweep, WasmtimeEngine};
use calimero_app_host::{Engine as _, Prepared};

use super::component::BAD_BUNDLE;
use crate::error::ApiError;

/// The most runs of a method in a row that go straight off the async workers.
const MAX_SKIPPED_ATTEMPTS: u32 = 1024;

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
    preparing: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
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
    fn cached(&self, bundle: &str) -> Option<Prepared> {
        self.prepared
            .lock()
            .ok()
            .and_then(|m| m.get(bundle).cloned())
    }

    /// The prepared component of `bundle`, else what `prepare` answers.
    ///
    /// Single-flight per bundle: concurrent first uses wait for one
    /// prepare and then read its result, instead of each compiling the component.
    pub(super) async fn prepared_or<F>(
        &self,
        bundle: &str,
        prepare: impl FnOnce() -> F,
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
        let _one_at_a_time = flight.lock().await;
        let result = match self.cached(bundle) {
            Some(p) => Ok(p),
            None => prepare().await,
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
    /// off the async workers. `422 BAD_BUNDLE` when the engine refuses it.
    pub(super) async fn prepare(
        &self,
        hash: &str,
        component: Vec<u8>,
    ) -> Result<Prepared, ApiError> {
        #[cfg(feature = "testing")]
        let _n = self
            .prepares
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (wasm, hash) = (Arc::clone(&self.app), hash.to_owned());
        tokio::task::spawn_blocking(move || wasm.prepare(&hash, &component))
            .await
            .map_err(|e| ApiError::internal(&e.to_string()))?
            .map_err(|e| ApiError::new(422, BAD_BUNDLE, &e.to_string()))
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
