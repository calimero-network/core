//! One run of a prepared component: a fresh store, a deadline, instantiate, call, and the
//! outcome the host core makes of it.
//!
//! ```text
//!  store ──► instantiate ──► call `handle` / `run` ──► settle fuel ──► HostCore::finish
//!  (Store)   (Instantiate)   (Call)                                    (Finish)
//! ```
//!
//! The names in brackets are the [`RunPhase`]s an observer is told.
//!
//! Spec: [One run](https://calimero-network.github.io/core/protocol/execution/#one-run).

use std::any::Any;
use std::panic::catch_unwind;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use calimero_app_host::{
    Budget, HostCore, Outcome, PrepareError, Prepared, Status, TimerCtx, TrapKind, Usage,
};
use wasmtime::component::InstancePre;
use wasmtime::Store;
use wasmtime::Trap;
use wasmtime::UpdateDeadline;

use crate::bindings::calimero::app::types::{AppError, InvocationKind};
use crate::bindings::{App, AppPre};
use crate::compute::{Compute, ComputePre};
use crate::errors::{classify, compile_error, Cancelled, HostPanic, Phase};
use crate::store::StoreData;
use crate::wasi::{self, SharedLog};
use crate::{WasmtimeEngine, World, EPOCH_TICK};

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

/// What a guest run returns: its result, its own error, or a trap.
type Ran = wasmtime::Result<Result<Vec<u8>, AppError>>;

impl WasmtimeEngine {
    /// Like [`calimero_app_host::Engine::invoke`], but the run also ends, detail
    /// [`CANCELLED`](crate::CANCELLED), at the next epoch tick after `cancel` is set from
    /// another thread.
    pub fn invoke_cancellable(
        &self,
        app: &Prepared,
        host: HostCore,
        budget: Budget,
        cancel: Arc<AtomicBool>,
    ) -> Outcome {
        self.run(app, host, budget, Some(cancel))
    }

    /// Have `observer` told how long each [`RunPhase`] of every run took (the node's
    /// `calimero_wasm_run_phase_seconds`). Set once; a second observer is ignored.
    pub fn observe_phases(&self, observer: PhaseObserver) {
        let _first = self.phases.set(observer);
    }

    /// Instantiates `app` in a fresh store, as a run does, and drops it without calling it:
    /// how long `instantiate` took and the fuel the component's start code spent (zero when
    /// instantiating runs no guest code). Splits the `instantiate` phase for
    /// `benches/run_phases.rs`.
    #[cfg(feature = "testing")]
    pub fn instantiate_only(&self, app: &Prepared, host: HostCore) -> (Duration, u64) {
        const FUEL: u64 = u64::MAX / 2;
        let pre = Pre::of(self.world, app).expect("prepared by this engine");
        let log = SharedLog::default();
        let mut store = self.store(host, &Budget::call(), &log);
        store.set_epoch_deadline(u64::MAX);
        store.set_fuel(FUEL).expect("fuel is on");
        let started = Instant::now();
        let instantiated = pre.instantiate(&mut store);
        let took = started.elapsed();
        let _instance = instantiated.expect("instantiate");
        (took, FUEL - store.get_fuel().expect("fuel is on"))
    }

    /// Runs `app` once under `budget`; `cancel`, when given, replaces the epoch deadline with
    /// a check of the flag and the wall clock on every tick.
    pub(crate) fn run(
        &self,
        app: &Prepared,
        host: HostCore,
        budget: Budget,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Outcome {
        let Some(pre) = Pre::of(self.world, app) else {
            let status = Status::Trap {
                kind: TrapKind::Fault,
                detail: "not prepared by this engine".to_owned(),
            };
            return host.finish(status, Vec::new(), Usage::default());
        };
        let request = Request::of(&host);

        let began = Instant::now();
        let log = SharedLog::default();
        let mut store = self.store(host, &budget, &log);
        set_deadline(&mut store, budget.wall_clock, cancel);

        let started = Instant::now();
        let mut instantiated = None;
        let ran = store.set_fuel(budget.fuel).and_then(|()| {
            // A host panic unwinds out of the wasm frames to here. Asserting unwind safety is
            // sound because a panic always ends the run as `Trap(Fault)`, and
            // `HostCore::finish` drops the diff and the events of any status but `Ok`, so
            // state a panic left half-updated never reaches the log; only the app log, which
            // is kept, is read afterwards.
            catch_unwind(AssertUnwindSafe(|| {
                let instance = pre.instantiate(&mut store)?;
                instantiated = Some(Instant::now());
                instance.call(&mut store, &request)
            }))
            .unwrap_or_else(|_| Err(wasmtime::Error::new(HostPanic)))
        });
        let called = Instant::now();

        self.observe(RunPhase::Store, began, started);
        let phase = match instantiated {
            Some(at) => {
                self.observe(RunPhase::Instantiate, started, at);
                self.observe(RunPhase::Call, at, called);
                Phase::Call
            }
            None => {
                self.observe(RunPhase::Instantiate, started, called);
                Phase::Instantiate
            }
        };

        let (ran, fuel) = settle_fuel(&mut store, budget.fuel, ran);
        let usage = Usage {
            fuel,
            cpu: started.elapsed(),
            writes: 0,
            peak_memory: store.data().limits.peak as u64,
        };
        let mut data = store.into_data();
        for line in wasi::drain(&log) {
            data.host.log(line);
        }
        let (status, result) = status_of(ran, phase);
        let outcome = data.host.finish(status, result, usage);
        self.observe(RunPhase::Finish, called, Instant::now());
        outcome
    }

    /// A store for one run, its limiter installed.
    fn store(&self, host: HostCore, budget: &Budget, log: &SharedLog) -> Store<StoreData> {
        StoreData::new(host, budget, log, self.max_memory_bytes).into_store(&self.engine)
    }

    /// Tell the observer, if any, that `phase` took from `from` to `to`.
    fn observe(&self, phase: RunPhase, from: Instant, to: Instant) {
        if let Some(observe) = self.phases.get() {
            observe(phase, to.saturating_duration_since(from));
        }
    }
}

/// A prepared component of either world, as [`Prepared::inner`] holds it.
pub(crate) enum Pre<'a> {
    App(&'a AppPre<StoreData>),
    Compute(&'a ComputePre<StoreData>),
}

impl<'a> Pre<'a> {
    /// The world's typed form of a linked component, for [`Prepared::inner`].
    pub(crate) fn link(
        world: World,
        linked: InstancePre<StoreData>,
    ) -> Result<Arc<dyn Any + Send + Sync>, PrepareError> {
        Ok(match world {
            World::App => Arc::new(AppPre::new(linked).map_err(compile_error)?),
            World::Compute => Arc::new(ComputePre::new(linked).map_err(compile_error)?),
        })
    }

    /// `app` as an engine of `world` prepared it; `None` if another engine did.
    fn of(world: World, app: &'a Prepared) -> Option<Self> {
        let inner = &*app.inner;
        match world {
            World::App => inner.downcast_ref().map(Pre::App),
            World::Compute => inner.downcast_ref().map(Pre::Compute),
        }
    }

    fn instantiate(&self, store: &mut Store<StoreData>) -> wasmtime::Result<Instance> {
        Ok(match self {
            Self::App(pre) => Instance::App(pre.instantiate(store)?),
            Self::Compute(pre) => Instance::Compute(pre.instantiate(store)?),
        })
    }
}

/// An instantiated component of either world.
enum Instance {
    App(App),
    Compute(Compute),
}

impl Instance {
    /// Calls the world's export: `handle` of an app, `run` of a compute component.
    fn call(&self, store: &mut Store<StoreData>, request: &Request) -> Ran {
        let Request { kind, method, args } = request;
        match self {
            Self::App(app) => app.call_handle(store, *kind, method, args),
            Self::Compute(compute) => compute.call_run(store, method, args),
        }
    }
}

/// What the guest's export is called with.
struct Request {
    kind: InvocationKind,
    method: String,
    args: Vec<u8>,
}

impl Request {
    /// The invocation `host` holds; a timer tick's `args` are the tick (see [`timer_args`]).
    fn of(host: &HostCore) -> Self {
        let inv = host.invocation();
        Self {
            kind: inv.kind.into(),
            method: inv.method.clone(),
            args: inv
                .timer
                .as_ref()
                .map_or_else(|| inv.args.clone(), timer_args),
        }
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

/// Ends the run once `wall_clock` has passed: by epoch ticks, or, with `cancel`, by a check
/// of the flag and the wall clock on every tick.
fn set_deadline(
    store: &mut Store<StoreData>,
    wall_clock: Duration,
    cancel: Option<Arc<AtomicBool>>,
) {
    let Some(cancel) = cancel else {
        let ticks = wall_clock.as_nanos().div_ceil(EPOCH_TICK.as_nanos()).max(1);
        store.set_epoch_deadline(u64::try_from(ticks).unwrap_or(u64::MAX));
        return;
    };
    let deadline = Instant::now() + wall_clock;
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

/// The fuel the run used, capped at `budget`. Every wrapped host call paid as it ran; what
/// is still owed (a resource's drop, which is not wrapped) is paid now, and a run that cannot
/// pay it ran out of fuel, whatever it returned. A run the epoch stopped (its wall clock or a
/// cancel, [`stopped_by_epoch`]) used its whole budget.
fn settle_fuel(store: &mut Store<StoreData>, budget: u64, ran: Ran) -> (Ran, u64) {
    if stopped_by_epoch(&ran) {
        return (ran, budget);
    }
    let owed = store.data_mut().host.take_host_fuel();
    let used = budget
        .saturating_sub(store.get_fuel().unwrap_or(0))
        .saturating_add(owed);
    let ran = match ran {
        Ok(_) if used > budget => Err(wasmtime::Error::new(Trap::OutOfFuel)),
        other => other,
    };
    (ran, used.min(budget))
}

/// Whether the epoch ended the run: its deadline passed (`Trap::Interrupt`) or the epoch
/// callback saw the cancel flag ([`Cancelled`]).
///
/// The store's fuel cannot say what such a run used. Compiled code keeps the fuel it is
/// burning in a local and writes it back to the store only around calls out of wasm (host
/// calls, libcalls that may consume fuel) and on return; wasmtime 51's epoch check calls the
/// epoch handler without writing it back first. So when the handler traps, `get_fuel` still
/// holds what the store had at the last write-back, often the fuel at the function's entry:
/// a guest that spun for its whole wall clock in one loop would look as if it used almost
/// nothing (measured: a 2 s loop read 50,354 fuel, as much as a method that returns at once).
/// The whole budget is the only number that never undercounts: the run had all of it and was
/// stopped only by time.
fn stopped_by_epoch(ran: &Ran) -> bool {
    ran.as_ref().err().is_some_and(|e| {
        matches!(e.downcast_ref::<Trap>(), Some(Trap::Interrupt))
            || e.downcast_ref::<Cancelled>().is_some()
    })
}

/// The status and result a run ended with.
fn status_of(ran: Ran, phase: Phase) -> (Status, Vec<u8>) {
    match ran {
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
    }
}
