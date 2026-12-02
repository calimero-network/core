//! The wasmtime engine for `calimero:app` components.
//!
//! One `wasmtime::Engine` serves every app. `prepare` checks a component's imports
//! against the world and the refusing WASI stubs, reads its ABI and compiles it through a
//! checked disk cache; `invoke` runs `handle` in a fresh store per call (so no state leaks
//! between callers) under fuel, an epoch deadline, memory, table and stack limits, and maps
//! every failure onto one `TrapKind`.
//!
//! Spec: [One run](https://calimero-network.github.io/core/protocol/execution/#one-run),
//! [Limits](https://calimero-network.github.io/core/protocol/limits/).
//! Crate guide: [`crates/app-engine-wasmtime/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/app-engine-wasmtime/AGENTS.md).

use std::panic::catch_unwind;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::PoisonError;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use calimero_app_host::{
    Abi, Budget, Engine, HostCore, Outcome, PrepareError, Prepared, Status, TimerCtx, TrapKind,
    Usage, DEFAULT_MEMORY_PAGES,
};
use calimero_app_wit::{allowed_imports, compute_allowed_imports, stubbed_imports};
use eyre::Result as EyreResult;
use wasmparser::Parser;
use wasmparser::Payload;
use wasmtime::component::Component;
use wasmtime::component::Linker;
use wasmtime::component::ResourceTable;
use wasmtime::Config;
use wasmtime::InstanceAllocationStrategy;
use wasmtime::PoolingAllocationConfig;
use wasmtime::ResourceLimiter;
use wasmtime::Store;
use wasmtime::StoreLimits;
use wasmtime::StoreLimitsBuilder;
use wasmtime::Trap;
use wasmtime::UpdateDeadline;
use wasmtime::WasmFeatures;
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi::WasiCtxBuilder;
use wasmtime_wasi::WasiCtxView;
use wasmtime_wasi::WasiView;

mod bindings;
mod cache;
mod compute;
mod errors;
mod fuel;
mod http;
mod run;
mod wasi;

use bindings::AppPre;
use cache::Cache;
pub use cache::{CacheSweep, CACHE_SWEEP_GRACE};
use compute::ComputePre;
use errors::{classify, Cancelled, GrowFailed, GrowRefused, HostPanic, Phase};

pub use errors::{CANCELLED, WALL_CLOCK_EXCEEDED};
pub use run::{ending_of, measure, ComputeRun, Ending, Measured, Reason, THREAD_CPU};
use wasi::{LogPipe, SharedLog};

/// Wasm stack per call, as in the v1 runtime.
pub const MAX_WASM_STACK: usize = 200 * 1024;
/// Table elements per store.
pub const MAX_TABLE_ELEMENTS: usize = 100_000;
/// Core instances per store: a `wasm32-wasip2` component instantiates several core
/// modules; memory stays bounded by the page limit.
pub const MAX_INSTANCES: usize = 20;
/// Linear memories per store, measured: a Rust `wasm32-wasip2` guest and a
/// componentize-js 0.23 guest each define exactly one. Checked statically at `prepare`
/// and again by the store's limiter.
pub const MAX_MEMORIES: usize = 1;
/// Tables per store, measured the same way: both toolchains define two (the module's
/// indirect-call table and the component shim's).
pub const MAX_TABLES: usize = 2;
/// Host resources (streams, pollables, cursors' backing entries) one store may hold.
pub const MAX_RESOURCES: usize = 4_096;
pub use calimero_app_wit::MAX_RANDOM_BYTES_PER_CALL;
/// How often the ticker thread advances the engine's epoch.
pub const EPOCH_TICK: Duration = Duration::from_millis(10);

const WASM_PAGE_BYTES: usize = 64 * 1024;
/// Largest memory a pool slot holds: 1,024 pages (64 MiB).
const MAX_MEMORY_BYTES: usize = DEFAULT_MEMORY_PAGES as usize * WASM_PAGE_BYTES;
/// Largest memory a compute run may be given: 65,536 pages (4 GiB), wasm32's whole space.
const COMPUTE_MAX_MEMORY_BYTES: usize = 65_536 * WASM_PAGE_BYTES;
/// Address space each pool slot reserves: wasm32's whole 4 GiB, so with the guard region
/// after it cranelift emits no bounds check on a load or store (under 4 GiB it emits one on
/// every access). Only `MAX_MEMORY_BYTES` of it is ever made accessible; the rest stays
/// `PROT_NONE` and uncommitted. 256 slots reserve about 1 TiB of virtual space.
pub const SLOT_RESERVATION_BYTES: u64 = 1 << 32;
/// Unmapped bytes after each slot: an access whose static offset is under this needs no
/// check either (wasmtime's default, named so the pool's size is all here).
const SLOT_GUARD_BYTES: u64 = 32 << 20;
// No `linear_memory_keep_resident` / `table_keep_resident`: measured with
// `benches/guest_memory.rs`, zeroing 64 KiB to 1 MiB in place on reuse made a call no
// faster than handing the touched pages back (1 MiB: 16.6 to 38 us per empty call).
/// Component instances alive at once across the node, and the core instances, memories
/// and tables the pool reserves for them.
const POOL_COMPONENT_INSTANCES: u32 = 256;
const POOL_CORE_INSTANCES_PER_INSTANCE: u32 = MAX_INSTANCES as u32;
const POOL_MEMORIES_PER_INSTANCE: u32 = MAX_MEMORIES as u32;
const POOL_TABLES_PER_INSTANCE: u32 = MAX_TABLES as u32;
/// Linear memory a pool slot keeps resident when it is reset for its next instance: the pages
/// a run dirtied up to this size are written back to their initial contents in place
/// (found with `PAGEMAP_SCAN`) instead of being dropped and faulted in again. Bounds the
/// resident memory the pool holds to this much per warm slot (wasmtime keeps up to 100).
const POOL_KEEP_RESIDENT_BYTES: usize = 1 << 20;
/// The same for a slot's tables.
const POOL_TABLE_KEEP_RESIDENT_BYTES: usize = 64 << 10;
/// Slot decommits wasmtime batches into one system call.
const POOL_DECOMMIT_BATCH: usize = 16;

/// Proposals refused at compile time. Several are compiled out with the crate
/// features anyway; naming them keeps the set explicit if a feature is turned back on.
const DISABLED_FEATURES: WasmFeatures = WasmFeatures::THREADS
    .union(WasmFeatures::SHARED_EVERYTHING_THREADS)
    .union(WasmFeatures::MULTI_MEMORY)
    .union(WasmFeatures::MEMORY64)
    .union(WasmFeatures::GC)
    .union(WasmFeatures::FUNCTION_REFERENCES)
    .union(WasmFeatures::EXCEPTIONS)
    .union(WasmFeatures::LEGACY_EXCEPTIONS)
    .union(WasmFeatures::STACK_SWITCHING)
    .union(WasmFeatures::TAIL_CALL)
    .union(WasmFeatures::WIDE_ARITHMETIC)
    .union(WasmFeatures::CUSTOM_PAGE_SIZES)
    .union(WasmFeatures::RELAXED_SIMD)
    .union(WasmFeatures::CM_ASYNC)
    .union(WasmFeatures::CM_MORE_ASYNC_BUILTINS)
    .union(WasmFeatures::CM_ASYNC_STACKFUL)
    .union(WasmFeatures::CM_THREADING)
    .union(WasmFeatures::CM_ERROR_CONTEXT)
    .union(WasmFeatures::CM_GC);

/// Interfaces are pinned to WASI 0.2.12 and `calimero:app` 0.5.11; an import of an older
/// patch of the same minor links through semver matching, so an app built before
/// a patch keeps running.
const PATCHED: [(&str, &str); 2] = [("wasi:", "0.2."), ("calimero:app/", "0.5.")];

/// The world an engine runs: replicas and job nodes never share one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum World {
    App,
    Compute,
}

/// Runs `calimero:app` components on wasmtime.
pub struct WasmtimeEngine {
    world: World,
    engine: wasmtime::Engine,
    linker: Linker<StoreData>,
    /// None on a compute engine: a job node keeps prepared components in memory only.
    cache: Option<Cache>,
    /// Most linear memory one run may be given.
    max_memory_bytes: usize,
    /// Address space each linear memory reserves (see `memory_reservation`).
    memory_reservation: u64,
    ticker_stop: Arc<AtomicBool>,
    /// How many components this engine compiled (a cache hit is not one).
    compiles: AtomicU64,
    /// Told each run's time by phase, once set ([`WasmtimeEngine::observe_phases`]).
    phases: std::sync::OnceLock<PhaseObserver>,
}

/// A part of one run's time, as [`WasmtimeEngine::observe_phases`] reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunPhase {
    /// The store and its host state, the memory limiter, the epoch deadline and the fuel.
    Store,
    /// The component's instance, from its pre-linked form.
    Instantiate,
    /// The guest's export: its own work and its host calls.
    Call,
    /// The host core's `finish` (the diff, the events, the answer) and the store's drop.
    Finish,
}

/// What [`WasmtimeEngine::observe_phases`] calls with each phase of each run.
pub type PhaseObserver = Arc<dyn Fn(RunPhase, Duration) + Send + Sync>;

impl WasmtimeEngine {
    /// One engine for every app, caching compiled components under `cache_dir`, with a
    /// ticker thread advancing the epoch every `EPOCH_TICK`.
    /// `cache_key` authenticates the cached artifacts: derive it from the node's
    /// storage key, so only this node's own compilations are ever loaded.
    pub fn new(cache_dir: PathBuf, cache_key: &[u8; 32]) -> EyreResult<Self> {
        Self::build(cache_dir, cache_key, POOL_COMPONENT_INSTANCES)
    }

    /// An engine whose pool holds only `instances` component instances, so tests can
    /// exhaust it.
    #[cfg(feature = "testing")]
    pub fn with_pool_size(
        cache_dir: PathBuf,
        cache_key: &[u8; 32],
        instances: u32,
    ) -> EyreResult<Self> {
        Self::build(cache_dir, cache_key, instances)
    }

    /// The engine of a job node: it prepares and runs compute components (world
    /// `calimero:app/compute`) only, on-demand instances instead of pool
    /// slots, NaN results canonicalized so floating point is bit-reproducible, memory up to
    /// 4 GiB, and no disk cache (a job node holds no key to authenticate one).
    pub fn for_compute() -> EyreResult<Self> {
        let mut config = Self::config();
        let _ = config.cranelift_nan_canonicalization(true);
        let engine = wasmtime::Engine::new(&config).map_err(report)?;
        Self::finish(
            World::Compute,
            engine,
            None,
            COMPUTE_MAX_MEMORY_BYTES,
            SLOT_RESERVATION_BYTES,
        )
    }

    fn build(cache_dir: PathBuf, cache_key: &[u8; 32], instances: u32) -> EyreResult<Self> {
        let (engine, reservation) = match Self::pooled(instances, SLOT_RESERVATION_BYTES) {
            Ok(engine) => (engine, SLOT_RESERVATION_BYTES),
            // A host that cannot reserve the address space (an `RLIMIT_AS`, a kernel with a
            // small virtual address space) still runs apps, with a bounds check on each
            // access, as every release before this one did.
            Err(error) => {
                // The operator's log gets the fallback, never the error's words;
                // wasmtime's mmap error is only at debug.
                tracing::warn!(
                    instances,
                    "cannot reserve 4 GiB per instance slot; linear memory accesses are bounds-checked"
                );
                tracing::debug!(%error, "the 4 GiB slot reservation failed");
                let reservation = MAX_MEMORY_BYTES as u64;
                (
                    Self::pooled(instances, reservation).map_err(report)?,
                    reservation,
                )
            }
        };
        let cache = Cache::new(cache_dir, &engine, cache_key)?;
        // A wasmtime or config change leaves every earlier artifact unloadable: drop them.
        // Which components are still needed only the node knows (`sweep_cache`).
        let _swept = cache.sweep(&|_| true);
        Self::finish(
            World::App,
            engine,
            Some(cache),
            MAX_MEMORY_BYTES,
            reservation,
        )
    }

    /// A replica engine whose pool reserves `reservation` bytes per memory slot. The pool's
    /// address space is reserved here, so a host that cannot give it fails here.
    fn pooled(instances: u32, reservation: u64) -> wasmtime::Result<wasmtime::Engine> {
        let mut pool = PoolingAllocationConfig::default();
        let _ = pool
            .total_component_instances(instances)
            .total_core_instances(instances.saturating_mul(POOL_CORE_INSTANCES_PER_INSTANCE))
            .total_memories(instances.saturating_mul(POOL_MEMORIES_PER_INSTANCE))
            .total_tables(instances.saturating_mul(POOL_TABLES_PER_INSTANCE))
            .max_memory_size(MAX_MEMORY_BYTES)
            .table_elements(MAX_TABLE_ELEMENTS);
        // A slot is reset for its next instance by scanning which pages the run dirtied
        // (`PAGEMAP_SCAN`, Linux 6.7+; `Auto` falls back to `madvise` elsewhere) and
        // writing back the first `POOL_KEEP_RESIDENT_BYTES` of them in place rather than
        // dropping them, with decommits batched and the tables kept resident too.
        // `benches/guest_memory.rs` (`noop`, the fixed cost of a call): 20.9-22.2 µs
        // before, 9.3-11.3 µs after; keeping memory resident without the scan was slower
        // (51 µs), and a compute-bound call is unchanged.
        let _ = pool
            .pagemap_scan(wasmtime::Enabled::Auto)
            .linear_memory_keep_resident(POOL_KEEP_RESIDENT_BYTES)
            .table_keep_resident(POOL_TABLE_KEEP_RESIDENT_BYTES)
            .decommit_batch_size(POOL_DECOMMIT_BATCH);
        let mut config = Self::config();
        let _ = config
            .memory_reservation(reservation)
            .memory_guard_size(SLOT_GUARD_BYTES)
            .allocation_strategy(InstanceAllocationStrategy::Pooling(pool));
        wasmtime::Engine::new(&config)
    }

    /// Address space each linear memory reserves: `SLOT_RESERVATION_BYTES` on a replica
    /// engine unless the host refused it (then `MAX_MEMORY_BYTES`, bounds-checked), and
    /// wasmtime's 64-bit default of 4 GiB on a compute engine.
    #[must_use]
    pub const fn memory_reservation(&self) -> u64 {
        self.memory_reservation
    }

    /// What every engine shares: fuel, epochs, the stack and the pinned feature set.
    fn config() -> Config {
        let mut config = Config::new();
        let _ = config
            .consume_fuel(true)
            .epoch_interruption(true)
            .max_wasm_stack(MAX_WASM_STACK)
            // The feature set is pinned: what Rust wasip2 and componentize-js
            // output needs (MVP, bulk memory, reference types, multi-value, SIMD, sign
            // extension, saturating conversions, the component model), nothing else.
            .wasm_features(DISABLED_FEATURES, false)
            .wasm_component_model(true);
        config
    }

    fn finish(
        world: World,
        engine: wasmtime::Engine,
        cache: Option<Cache>,
        max_memory_bytes: usize,
        memory_reservation: u64,
    ) -> EyreResult<Self> {
        let mut linker = Linker::new(&engine);
        match world {
            World::App => bindings::add_to_linker(&mut linker).map_err(report)?,
            World::Compute => compute::add_to_linker(&mut linker).map_err(report)?,
        }
        wasi::add_to_linker(&mut linker).map_err(report)?;
        // Every host call that does work pays its fuel where it happens (`fuel.rs`): the
        // charged versions shadow the plain ones linked above.
        linker.allow_shadowing(true);
        fuel::charge_calls(&mut linker, world).map_err(report)?;
        linker.allow_shadowing(false);

        let ticker_stop = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&ticker_stop);
        let ticking = engine.clone();
        let _ = thread::Builder::new()
            .name("wasm-epoch".to_owned())
            .spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    thread::sleep(EPOCH_TICK);
                    ticking.increment_epoch();
                }
            })?;
        Ok(Self {
            world,
            engine,
            linker,
            cache,
            max_memory_bytes,
            memory_reservation,
            ticker_stop,
            compiles: AtomicU64::new(0),
            phases: std::sync::OnceLock::new(),
        })
    }
}

impl Drop for WasmtimeEngine {
    fn drop(&mut self) {
        self.ticker_stop.store(true, Ordering::Relaxed);
    }
}

impl Engine for WasmtimeEngine {
    fn prepare(&self, bundle_hash: &str, component: &[u8]) -> Result<Prepared, PrepareError> {
        let abi = self.abi_of(component)?;
        let compile_now = || {
            let _n = self.compiles.fetch_add(1, Ordering::Relaxed);
            Component::new(&self.engine, component)
                .map_err(|e| PrepareError::Compile(e.to_string()))
        };
        let compiled: Component = match &self.cache {
            Some(cache) => cache.load_or_compile(&self.engine, component, compile_now)?,
            None => compile_now()?,
        };
        let pre = self
            .linker
            .instantiate_pre(&compiled)
            .map_err(|e| PrepareError::Compile(e.to_string()))?;
        let inner: Arc<dyn std::any::Any + Send + Sync> = match self.world {
            World::App => Arc::new(AppPre::new(pre).map_err(compile)?),
            World::Compute => Arc::new(ComputePre::new(pre).map_err(compile)?),
        };
        Ok(Prepared {
            hash: bundle_hash.to_owned(),
            abi,
            inner,
        })
    }

    fn invoke(&self, app: &Prepared, host: HostCore, budget: Budget) -> Outcome {
        self.run(app, host, budget, None)
    }
}

impl WasmtimeEngine {
    /// The ABI [`Engine::prepare`] would give `component`, after every check it makes
    /// before compiling (imports, the ABI and its world, defined memories), without
    /// compiling it: what a node needs to read a compute component's methods and caps.
    pub fn abi_of(&self, component: &[u8]) -> Result<Abi, PrepareError> {
        let imports = calimero_app_build::imports_of(component)
            .map_err(|e| PrepareError::Compile(e.to_string()))?;
        if let Some(forbidden) = imports.into_iter().find(|i| !import_allowed(self.world, i)) {
            return Err(PrepareError::ForbiddenImport(forbidden));
        }
        let abi = calimero_app_build::abi_of(component)
            .map_err(|e| PrepareError::BadAbi(e.to_string()))?
            .ok_or(PrepareError::NoAbi)?;
        let names_compute_world = abi["world"]
            .as_str()
            .is_some_and(calimero_app_wit::names_compute_world);
        if names_compute_world != (self.world == World::Compute) {
            return Err(PrepareError::BadAbi(format!(
                "the ABI is for the {} world, this engine runs the {} world",
                if names_compute_world {
                    "compute"
                } else {
                    "app"
                },
                if self.world == World::Compute {
                    "compute"
                } else {
                    "app"
                },
            )));
        }
        let abi = Abi::from_json(&abi)?;
        let memories = defined_memories(component)?;
        if memories > MAX_MEMORIES {
            return Err(PrepareError::Compile(format!(
                "component defines {memories} memories; at most {MAX_MEMORIES}"
            )));
        }
        Ok(abi)
    }

    /// Deletes the cached artifacts no longer needed: those of components `live` refuses
    /// (by their SHA-256, lowercase hex), of another wasmtime or engine config, and temp
    /// files a crashed write left, each once unmodified for [`CACHE_SWEEP_GRACE`]. A
    /// component deleted here that comes back is compiled again. Blocking file work. A
    /// compute engine has no cache and deletes nothing.
    pub fn sweep_cache(&self, live: impl Fn(&str) -> bool) -> CacheSweep {
        self.cache
            .as_ref()
            .map_or_else(CacheSweep::default, |c| c.sweep(&live))
    }

    /// How many components this engine has compiled since it was made; a component
    /// loaded from the disk cache is not counted.
    #[must_use]
    pub fn compiles(&self) -> u64 {
        self.compiles.load(Ordering::Relaxed)
    }

    /// Have `observer` told how long each [`RunPhase`] of every run took (the node's
    /// `calimero_wasm_run_phase_seconds`). Set once; a second observer is ignored.
    pub fn observe_phases(&self, observer: PhaseObserver) {
        let _first = self.phases.set(observer);
    }

    /// Tell the observer, if any, that `phase` took from `from` to `to`.
    fn observe(&self, phase: RunPhase, from: Instant, to: Instant) {
        if let Some(observe) = self.phases.get() {
            observe(phase, to.saturating_duration_since(from));
        }
    }

    /// Instantiates `app` in a fresh store, as a run does, and drops it without calling it:
    /// how long `instantiate` took and the fuel the component's start code spent (zero when
    /// instantiating runs no guest code). Splits the `instantiate` phase for
    /// `benches/run_phases.rs`.
    #[cfg(feature = "testing")]
    pub fn instantiate_only(&self, app: &Prepared, host: HostCore) -> (Duration, u64) {
        const FUEL: u64 = u64::MAX / 2;
        let budget = Budget::call();
        let log: SharedLog = Arc::default();
        let mut store = Store::new(
            &self.engine,
            StoreData::new(host, &budget, &log, self.max_memory_bytes),
        );
        store.limiter(|d| &mut d.limits);
        store.set_epoch_deadline(u64::MAX);
        store.set_fuel(FUEL).expect("fuel is on");
        let started = Instant::now();
        let instantiated = match self.world {
            World::App => (*app.inner)
                .downcast_ref::<AppPre<StoreData>>()
                .expect("prepared by this engine")
                .instantiate(&mut store)
                .map(drop),
            World::Compute => (*app.inner)
                .downcast_ref::<ComputePre<StoreData>>()
                .expect("prepared by this engine")
                .instantiate(&mut store)
                .map(drop),
        };
        let took = started.elapsed();
        instantiated.expect("instantiate");
        (took, FUEL - store.get_fuel().expect("fuel is on"))
    }

    /// Like [`Engine::invoke`], but the run also ends, detail [`CANCELLED`], at the next
    /// epoch tick after `cancel` is set from another thread.
    pub fn invoke_cancellable(
        &self,
        app: &Prepared,
        host: HostCore,
        budget: Budget,
        cancel: Arc<AtomicBool>,
    ) -> Outcome {
        self.run(app, host, budget, Some(cancel))
    }

    fn run(
        &self,
        app: &Prepared,
        host: HostCore,
        budget: Budget,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Outcome {
        let pre = match self.world {
            World::App => (*app.inner)
                .downcast_ref::<AppPre<StoreData>>()
                .map(Pre::App),
            World::Compute => (*app.inner)
                .downcast_ref::<ComputePre<StoreData>>()
                .map(Pre::Compute),
        };
        let Some(pre) = pre else {
            let status = trap(TrapKind::Fault, "not prepared by this engine");
            return host.finish(status, Vec::new(), Usage::default());
        };
        let inv = host.invocation();
        let args = inv
            .timer
            .as_ref()
            .map_or_else(|| inv.args.clone(), timer_args);
        let (kind, method) = (inv.kind.into(), inv.method.clone());

        let began = Instant::now();
        let log: SharedLog = Arc::default();
        let mut store = Store::new(
            &self.engine,
            StoreData::new(host, &budget, &log, self.max_memory_bytes),
        );
        store.limiter(|d| &mut d.limits);
        let ticks = budget
            .wall_clock
            .as_nanos()
            .div_ceil(EPOCH_TICK.as_nanos())
            .max(1);
        match cancel {
            None => store.set_epoch_deadline(u64::try_from(ticks).unwrap_or(u64::MAX)),
            Some(cancel) => {
                // Every tick looks at the flag and the wall clock.
                let deadline = Instant::now() + budget.wall_clock;
                store.set_epoch_deadline(1);
                store.epoch_deadline_callback(move |_| {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(wasmtime::Error::new(Cancelled));
                    }
                    if Instant::now() >= deadline {
                        return Err(wasmtime::Error::new(Trap::Interrupt));
                    }
                    Ok(UpdateDeadline::Continue(1))
                });
            }
        }
        let started = Instant::now();
        let mut instantiated = None;
        let mut phase = Phase::Instantiate;
        let ran = store.set_fuel(budget.fuel).and_then(|()| {
            // A host panic unwinds out of the wasm frames to here. Asserting unwind
            // safety is sound because a panic always ends the run as `Trap(Fault)`, and
            // `HostCore::finish` drops the diff and the events of any status but `Ok`, so
            // state a panic left half-updated never reaches the log; only the app log,
            // which is kept, is read afterwards.
            catch_unwind(AssertUnwindSafe(|| match pre {
                Pre::App(pre) => {
                    let instance = pre.instantiate(&mut store)?;
                    instantiated = Some(Instant::now());
                    phase = Phase::Call;
                    instance.call_handle(&mut store, kind, &method, &args)
                }
                Pre::Compute(pre) => {
                    let instance = pre.instantiate(&mut store)?;
                    instantiated = Some(Instant::now());
                    phase = Phase::Call;
                    instance.call_run(&mut store, &method, &args)
                }
            }))
            .unwrap_or_else(|_| Err(wasmtime::Error::new(HostPanic)))
        });
        let called = Instant::now();
        self.observe(RunPhase::Store, began, started);
        match instantiated {
            Some(at) => {
                self.observe(RunPhase::Instantiate, started, at);
                self.observe(RunPhase::Call, at, called);
            }
            None => self.observe(RunPhase::Instantiate, started, called),
        }
        // Every wrapped host call paid as it ran; what is still owed (a resource's drop, which
        // is not wrapped) is paid now: a run that cannot pay it ran out of fuel.
        let owed = store.data_mut().host.take_host_fuel();
        let used = budget
            .fuel
            .saturating_sub(store.get_fuel().unwrap_or(0))
            .saturating_add(owed);
        let ran = match ran {
            Ok(Ok(_) | Err(_)) if used > budget.fuel => Err(wasmtime::Error::new(Trap::OutOfFuel)),
            Ok(result) => Ok(result),
            Err(error) => Err(error),
        };
        let usage = Usage {
            fuel: used.min(budget.fuel),
            cpu: started.elapsed(),
            writes: 0,
            peak_memory: store.data().limits.peak as u64,
        };

        let mut data = store.into_data();
        let lines = log.lock().unwrap_or_else(PoisonError::into_inner).drain();
        for line in lines {
            data.host.log(line);
        }
        let (status, result) = match ran {
            Ok(Ok(result)) => (Status::Ok, result),
            Ok(Err(error)) => (
                Status::AppError {
                    code: error.code,
                    message: error.message,
                },
                Vec::new(),
            ),
            Err(error) => {
                let (kind, detail) = classify(&error, phase);
                (Status::Trap { kind, detail }, Vec::new())
            }
        };
        let outcome = data.host.finish(status, result, usage);
        self.observe(RunPhase::Finish, called, Instant::now());
        outcome
    }
}

fn compile(error: wasmtime::Error) -> PrepareError {
    PrepareError::Compile(error.to_string())
}

/// A prepared component of either world.
enum Pre<'a> {
    App(&'a AppPre<StoreData>),
    Compute(&'a ComputePre<StoreData>),
}

/// `wasmtime::Error` is not a `std::error::Error`, so `?` can't lift it into eyre.
fn report(error: wasmtime::Error) -> eyre::Report {
    eyre::eyre!("{error:#}")
}

fn trap(kind: TrapKind, detail: &str) -> Status {
    Status::Trap {
        kind,
        detail: detail.to_owned(),
    }
}

/// An import is allowed if the engine's world or the refusing WASI stubs list it, or if it is
/// a WASI or `calimero:app` interface they list at a patch of the same minor no newer than the
/// listed one.
fn import_allowed(world: World, import: &str) -> bool {
    let world_imports = match world {
        World::App => allowed_imports(),
        World::Compute => compute_allowed_imports(),
    };
    let listed = || world_imports.iter().chain(stubbed_imports());
    if listed().any(|l| *l == import) {
        return true;
    }
    let Some((interface, version)) = import.split_once('@') else {
        return false;
    };
    let Some(patch) = patch_of(interface, version) else {
        return false;
    };
    listed().any(|l| {
        l.split_once('@').is_some_and(|(li, lv)| {
            li == interface && patch_of(li, lv).is_some_and(|max| patch <= max)
        })
    })
}

/// Linear memories the component's core modules define, counted before compiling.
fn defined_memories(component: &[u8]) -> Result<usize, PrepareError> {
    let mut count = 0usize;
    for payload in Parser::new(0).parse_all(component) {
        let payload = payload.map_err(|e| PrepareError::Compile(e.to_string()))?;
        if let Payload::MemorySection(section) = payload {
            count = count.saturating_add(section.count() as usize);
        }
    }
    Ok(count)
}

/// The patch number of a `wasi:*@0.2.<patch>` or `calimero:app/*@0.5.<patch>` version.
fn patch_of(interface: &str, version: &str) -> Option<u32> {
    let (_, minor) = PATCHED
        .iter()
        .find(|(prefix, _)| interface.starts_with(prefix))?;
    version.strip_prefix(minor)?.parse().ok()
}

/// A store's data: the host core plus what wasmtime-wasi needs. One per invocation.
pub(crate) struct StoreData {
    pub(crate) host: HostCore,
    table: ResourceTable,
    wasi: WasiCtx,
    limits: Limits,
}

impl StoreData {
    fn new(host: HostCore, budget: &Budget, log: &SharedLog, max_memory_bytes: usize) -> Self {
        let memory_bytes = (budget.memory_pages as usize)
            .saturating_mul(WASM_PAGE_BYTES)
            .min(max_memory_bytes);
        let wasi = WasiCtxBuilder::new()
            .stdout(LogPipe::stdout(log))
            .stderr(LogPipe::stderr(log))
            .build();
        let mut table = ResourceTable::new();
        table.set_max_capacity(MAX_RESOURCES);
        Self {
            host,
            table,
            wasi,
            limits: Limits {
                inner: StoreLimitsBuilder::new()
                    .memory_size(memory_bytes)
                    .table_elements(MAX_TABLE_ELEMENTS)
                    .instances(MAX_INSTANCES)
                    .memories(MAX_MEMORIES)
                    .tables(MAX_TABLES)
                    .build(),
                peak: 0,
            },
        }
    }
}

impl WasiView for StoreData {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

/// `StoreLimits`, except that a refused growth traps `GrowRefused` instead of handing the
/// guest a failed `memory.grow`, so the run ends `Trap(OutOfMemory)`; it also records the
/// peak memory it granted.
struct Limits {
    inner: StoreLimits,
    /// The most linear memory the limiter granted, in bytes.
    peak: usize,
}

impl ResourceLimiter for Limits {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if self.inner.memory_growing(current, desired, maximum)? {
            self.peak = self.peak.max(desired);
            return Ok(true);
        }
        Err(wasmtime::Error::new(GrowRefused))
    }

    fn memory_grow_failed(&mut self, _error: wasmtime::Error) -> wasmtime::Result<()> {
        Err(wasmtime::Error::new(GrowFailed))
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if self.inner.table_growing(current, desired, maximum)? {
            return Ok(true);
        }
        Err(wasmtime::Error::new(GrowRefused))
    }

    fn table_grow_failed(&mut self, _error: wasmtime::Error) -> wasmtime::Result<()> {
        Err(wasmtime::Error::new(GrowRefused))
    }

    fn instances(&self) -> usize {
        self.inner.instances()
    }

    fn tables(&self) -> usize {
        self.inner.tables()
    }

    fn memories(&self) -> usize {
        self.inner.memories()
    }
}

/// The `args` of a timer tick, as the guest reads them: the slot and the previous applied
/// slot, in milliseconds, as decimal strings. The host core holds the tick
/// (`Invocation::timer`), so a timer invocation's own `args` are ignored.
fn timer_args(tick: &TimerCtx) -> Vec<u8> {
    let previous = tick
        .previous_ms
        .map_or_else(|| "null".to_owned(), |p| format!("\"{p}\""));
    format!(
        "{{\"scheduled\":\"{}\",\"previous\":{previous}}}",
        tick.scheduled_ms
    )
    .into_bytes()
}

#[cfg(test)]
mod tests {
    use super::{import_allowed, World};

    #[test]
    fn files_at_0_5_0_is_accepted_though_that_interface_first_shipped_at_0_5_1() {
        assert!(import_allowed(World::App, "calimero:app/files@0.5.0"));
        assert!(import_allowed(World::App, "calimero:app/files@0.5.1"));
        assert!(import_allowed(World::App, "calimero:app/files@0.5.11"));
        assert!(!import_allowed(World::App, "calimero:app/files@0.5.12"));
    }

    #[test]
    fn the_compute_world_allows_job_files_and_wasi_but_no_state_or_http() {
        assert!(import_allowed(World::Compute, "calimero:app/job@0.5.11"));
        assert!(import_allowed(World::Compute, "calimero:app/files@0.5.11"));
        assert!(import_allowed(World::Compute, "wasi:random/random@0.2.12"));
        assert!(import_allowed(World::Compute, "wasi:cli/stdin@0.2.9"));
        for import in [
            "calimero:app/storage@0.5.11",
            "calimero:app/xcall@0.5.11",
            "calimero:app/context@0.5.11",
            "calimero:app/runs@0.5.11",
            "wasi:http/outgoing-handler@0.2.12",
            "wasi:http/types@0.2.12",
        ] {
            assert!(!import_allowed(World::Compute, import), "{import}");
        }
        assert!(!import_allowed(World::App, "calimero:app/job@0.5.11"));
        assert!(import_allowed(World::App, "calimero:app/runs@0.5.11"));
    }

    #[test]
    fn imports_match_the_lists_with_older_patches_only() {
        assert!(import_allowed(World::App, "calimero:app/storage@0.5.11"));
        assert!(import_allowed(World::App, "calimero:app/storage@0.5.1"));
        assert!(import_allowed(World::App, "calimero:app/storage@0.5.0"));
        assert!(!import_allowed(World::App, "calimero:app/storage@0.5.12"));
        assert!(!import_allowed(World::App, "calimero:app/storage@0.6.0"));
        assert!(!import_allowed(World::App, "calimero:app/nothing@0.5.0"));
        assert!(import_allowed(World::App, "wasi:cli/stdin@0.2.12"));
        assert!(import_allowed(World::App, "wasi:cli/stdin@0.2.0"));
        assert!(import_allowed(World::App, "wasi:http/types@0.2.10"));
        assert!(!import_allowed(World::App, "wasi:cli/stdin@0.2.13"));
        assert!(!import_allowed(World::App, "wasi:cli/stdin@0.3.0"));
        assert!(!import_allowed(World::App, "wasi:sockets/tcp@0.2.12"));
        assert!(!import_allowed(World::App, "wasi:sockets/tcp@0.2.9"));
        assert!(import_allowed(
            World::App,
            "wasi:random/insecure-seed@0.2.9"
        ));
        assert!(!import_allowed(World::App, "wasi:random/insecure@0.2.12"));
        assert!(!import_allowed(World::App, "calimero:app/storage@0.4.0"));
        assert!(!import_allowed(World::App, "wasi:cli/stdin"));
    }
}
