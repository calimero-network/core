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
use std::sync::{Arc, Mutex};

use calimero_app_engine_wasmtime::{CacheSweep, WasmtimeEngine};
use calimero_app_host::{Engine as _, Prepared};

use super::component::BAD_BUNDLE;
use crate::error::ApiError;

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
        }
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
