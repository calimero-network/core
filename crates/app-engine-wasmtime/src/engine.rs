//! [`WasmtimeEngine`]: building an engine for a world, preparing components, and the cache.
//!
//! Spec: [One run](https://calimero-network.github.io/core/protocol/execution/#one-run).

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use calimero_app_host::{Abi, Budget, Engine, HostCore, Outcome, PrepareError, Prepared};
use eyre::Result as EyreResult;
use wasmtime::component::Component;
use wasmtime::component::Linker;

use crate::cache::{Cache, CacheSweep};
use crate::config::{self, COMPUTE_MAX_MEMORY_BYTES, MAX_MEMORY_BYTES, POOL_COMPONENT_INSTANCES};
use crate::errors::{compile_error, report};
use crate::invoke::{PhaseObserver, Pre};
use crate::store::StoreData;
use crate::{bindings, compute, fuel, imports, wasi};
use crate::{World, EPOCH_TICK, SLOT_RESERVATION_BYTES};

/// Runs `calimero:app` components on wasmtime.
pub struct WasmtimeEngine {
    pub(crate) world: World,
    pub(crate) engine: wasmtime::Engine,
    linker: Linker<StoreData>,
    /// None on a compute engine: a job node keeps prepared components in memory only.
    cache: Option<Cache>,
    /// Most linear memory one run may be given.
    pub(crate) max_memory_bytes: usize,
    /// Address space each linear memory reserves (see [`Self::memory_reservation`]).
    memory_reservation: u64,
    /// How many components this engine compiled (a cache hit is not one).
    compiles: AtomicU64,
    /// Told each run's time by phase, once set ([`WasmtimeEngine::observe_phases`]).
    pub(crate) phases: OnceLock<PhaseObserver>,
    /// Advances `engine`'s epoch while this engine lives.
    _ticker: EpochTicker,
}

impl WasmtimeEngine {
    /// One engine for every app, caching compiled components under `cache_dir`, with a
    /// ticker thread advancing the epoch every [`EPOCH_TICK`].
    /// `cache_key` authenticates the cached artifacts: derive it from the node's
    /// storage key, so only this node's own compilations are ever loaded.
    pub fn new(cache_dir: PathBuf, cache_key: &[u8; 32]) -> EyreResult<Self> {
        Self::replica(cache_dir, cache_key, POOL_COMPONENT_INSTANCES)
    }

    /// An engine whose pool holds only `instances` component instances, so tests can
    /// exhaust it.
    #[cfg(feature = "testing")]
    pub fn with_pool_size(
        cache_dir: PathBuf,
        cache_key: &[u8; 32],
        instances: u32,
    ) -> EyreResult<Self> {
        Self::replica(cache_dir, cache_key, instances)
    }

    /// The engine of a job node: it prepares and runs compute components (world
    /// `calimero:app/compute`) only, on-demand instances instead of pool slots, NaN results
    /// canonicalized so floating point is bit-reproducible, memory up to 4 GiB, and no disk
    /// cache (a job node holds no key to authenticate one).
    pub fn for_compute() -> EyreResult<Self> {
        let engine = wasmtime::Engine::new(&config::compute()).map_err(report)?;
        Self::assemble(
            World::Compute,
            engine,
            None,
            COMPUTE_MAX_MEMORY_BYTES,
            SLOT_RESERVATION_BYTES,
        )
    }

    /// A replica engine over a pool of `instances` slots, with its disk cache.
    fn replica(cache_dir: PathBuf, cache_key: &[u8; 32], instances: u32) -> EyreResult<Self> {
        let (engine, reservation) = Self::pool_with_fallback(instances)?;
        let cache = Cache::new(cache_dir, &engine, cache_key)?;
        // A wasmtime or config change leaves every earlier artifact unloadable: drop them.
        // Which components are still needed only the node knows (`sweep_cache`).
        let _swept = cache.sweep(&|_| true);
        Self::assemble(
            World::App,
            engine,
            Some(cache),
            MAX_MEMORY_BYTES,
            reservation,
        )
    }

    /// The pooled engine and the address space each slot reserves: 4 GiB, or, on a host that
    /// cannot reserve that much (an `RLIMIT_AS`, a small virtual address space), only the
    /// slot's own memory, with a bounds check on each access.
    fn pool_with_fallback(instances: u32) -> EyreResult<(wasmtime::Engine, u64)> {
        let full = wasmtime::Engine::new(&config::pooled(instances, SLOT_RESERVATION_BYTES));
        let error = match full {
            Ok(engine) => return Ok((engine, SLOT_RESERVATION_BYTES)),
            Err(error) => error,
        };
        // The operator's log gets the fallback, never the error's words; wasmtime's mmap
        // error is only at debug.
        tracing::warn!(
            instances,
            "cannot reserve 4 GiB per instance slot; linear memory accesses are bounds-checked"
        );
        tracing::debug!(%error, "the 4 GiB slot reservation failed");
        let reservation = MAX_MEMORY_BYTES as u64;
        let engine =
            wasmtime::Engine::new(&config::pooled(instances, reservation)).map_err(report)?;
        Ok((engine, reservation))
    }

    /// Links the world, WASI and the fuel-charging wrappers, and starts the epoch ticker.
    fn assemble(
        world: World,
        engine: wasmtime::Engine,
        cache: Option<Cache>,
        max_memory_bytes: usize,
        memory_reservation: u64,
    ) -> EyreResult<Self> {
        let mut linker = Linker::new(&engine);
        match world {
            World::App => bindings::add_to_linker(&mut linker),
            World::Compute => compute::add_to_linker(&mut linker),
        }
        .map_err(report)?;
        wasi::add_to_linker(&mut linker).map_err(report)?;
        // Every host call that does work pays its fuel where it happens (`fuel.rs`): the
        // charged versions shadow the plain ones linked above.
        linker.allow_shadowing(true);
        fuel::charge_calls(&mut linker, world).map_err(report)?;
        linker.allow_shadowing(false);

        let ticker = EpochTicker::start(engine.clone())?;
        Ok(Self {
            world,
            engine,
            linker,
            cache,
            max_memory_bytes,
            memory_reservation,
            compiles: AtomicU64::new(0),
            phases: OnceLock::new(),
            _ticker: ticker,
        })
    }

    /// Address space each linear memory reserves: [`SLOT_RESERVATION_BYTES`] on a replica
    /// engine unless the host refused it (then the 64 MiB slot itself, bounds-checked), and
    /// wasmtime's 64-bit default of 4 GiB on a compute engine.
    #[must_use]
    pub const fn memory_reservation(&self) -> u64 {
        self.memory_reservation
    }

    /// The ABI [`Engine::prepare`] would give `component`, after every check it makes
    /// before compiling (imports, the ABI and its world, defined memories), without
    /// compiling it: what a node needs to read a compute component's methods and caps.
    pub fn abi_of(&self, component: &[u8]) -> Result<Abi, PrepareError> {
        imports::check(self.world, component)?;
        let abi = calimero_app_build::abi_of(component)
            .map_err(|e| PrepareError::BadAbi(e.to_string()))?
            .ok_or(PrepareError::NoAbi)?;
        let abi_world = if abi["world"]
            .as_str()
            .is_some_and(calimero_app_wit::names_compute_world)
        {
            World::Compute
        } else {
            World::App
        };
        if abi_world != self.world {
            return Err(PrepareError::BadAbi(format!(
                "the ABI is for the {} world, this engine runs the {} world",
                abi_world.name(),
                self.world.name(),
            )));
        }
        let abi = Abi::from_json(&abi)?;
        imports::check_memories(component)?;
        Ok(abi)
    }

    /// Deletes the cached artifacts no longer needed: those of components `live` refuses
    /// (by their SHA-256, lowercase hex), of another wasmtime or engine config, and temp
    /// files a crashed write left, each once unmodified for
    /// [`CACHE_SWEEP_GRACE`](crate::CACHE_SWEEP_GRACE). A component deleted here that comes
    /// back is compiled again. Blocking file work. A compute engine has no cache and deletes
    /// nothing.
    pub fn sweep_cache(&self, live: impl Fn(&str) -> bool) -> CacheSweep {
        self.cache
            .as_ref()
            .map_or_else(CacheSweep::default, |c| c.sweep(&live))
    }

    /// Whether the cache holds `component` (its SHA-256, lowercase hex) compiled, unchecked.
    #[must_use]
    pub fn is_cached(&self, component: &str) -> bool {
        self.cache.as_ref().is_some_and(|c| c.has(component))
    }

    /// How many components this engine has compiled since it was made; a component
    /// loaded from the disk cache is not counted.
    #[must_use]
    pub fn compiles(&self) -> u64 {
        self.compiles.load(Ordering::Relaxed)
    }

    /// Compiles `component`, counting it.
    fn compile(&self, component: &[u8]) -> Result<Component, PrepareError> {
        let _n = self.compiles.fetch_add(1, Ordering::Relaxed);
        Component::new(&self.engine, component).map_err(compile_error)
    }
}

impl Engine for WasmtimeEngine {
    fn prepare(&self, bundle_hash: &str, component: &[u8]) -> Result<Prepared, PrepareError> {
        let abi = self.abi_of(component)?;
        let compiled = match &self.cache {
            Some(cache) => {
                cache.load_or_compile(&self.engine, component, || self.compile(component))?
            }
            None => self.compile(component)?,
        };
        let linked = self
            .linker
            .instantiate_pre(&compiled)
            .map_err(compile_error)?;
        Ok(Prepared {
            hash: bundle_hash.to_owned(),
            abi: Arc::new(abi),
            inner: Pre::link(self.world, linked)?,
        })
    }

    fn invoke(&self, app: &Prepared, host: HostCore, budget: Budget) -> Outcome {
        self.run(app, host, budget, None)
    }
}

/// The thread that advances an engine's epoch every [`EPOCH_TICK`], stopped on drop.
struct EpochTicker {
    stop: Arc<AtomicBool>,
}

impl EpochTicker {
    fn start(engine: wasmtime::Engine) -> EyreResult<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let _thread = thread::Builder::new()
            .name("wasm-epoch".to_owned())
            .spawn(move || {
                let start = Instant::now();
                let wake = || {
                    thread::sleep(EPOCH_TICK);
                    start.elapsed()
                };
                tick_while(&stopped, EPOCH_TICK, wake, || engine.increment_epoch());
            })?;
        Ok(Self { stop })
    }
}

/// Calls `on_tick` once per `tick` of wall time until `stop`. A late wake-up makes up the
/// ticks it missed, so a run's wall clock in epochs does not stretch under load.
/// `wake` sleeps and answers the time since the start.
fn tick_while(
    stop: &AtomicBool,
    tick: Duration,
    mut wake: impl FnMut() -> Duration,
    mut on_tick: impl FnMut(),
) {
    let mut fired: u128 = 0;
    while !stop.load(Ordering::Relaxed) {
        let due = wake().as_nanos() / tick.as_nanos();
        while fired < due {
            on_tick();
            fired += 1;
        }
    }
}

impl Drop for EpochTicker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ticker_keeps_wall_time_when_its_wake_ups_run_late() {
        let stop = AtomicBool::new(false);
        let ticks = AtomicU64::new(0);
        // On time, late, far behind, and too early for another tick.
        let mut wakes = [10, 24, 500, 505, 1_000].into_iter().peekable();
        let mut seen = Vec::new();
        let wake = || {
            seen.push(ticks.load(Ordering::Relaxed));
            let at = wakes.next().unwrap();
            stop.store(wakes.peek().is_none(), Ordering::Relaxed);
            Duration::from_millis(at)
        };
        tick_while(&stop, Duration::from_millis(10), wake, || {
            let _prev = ticks.fetch_add(1, Ordering::Relaxed);
        });
        assert_eq!(seen, [0, 1, 2, 50, 50]);
        assert_eq!(ticks.into_inner(), 100);
    }
}
