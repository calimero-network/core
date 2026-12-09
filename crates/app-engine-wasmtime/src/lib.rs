//! The wasmtime engine for `calimero:app` components.
//!
//! One [`WasmtimeEngine`] serves every app of a world. `prepare` checks a component's
//! imports against the world and the refusing WASI stubs, reads its ABI and compiles it
//! through a checked disk cache; `invoke` runs `handle` in a fresh store per call (so no state leaks between callers) under fuel, an epoch deadline, memory, table
//! and stack limits, and maps every failure onto one `TrapKind`.
//!
//! Where things live:
//!
//! | module        | what it holds                                                     |
//! |---------------|-------------------------------------------------------------------|
//! | `engine`      | [`WasmtimeEngine`]: building, `prepare`, `abi_of`, the cache API  |
//! | `config`      | the wasmtime `Config` and the pooling allocator's sizes           |
//! | `imports`     | which imports a world accepts, and the defined-memory count       |
//! | `invoke`      | one run: store, deadline, instantiate, call, usage, status        |
//! | `store`       | the store's data and its memory limiter                           |
//! | `bindings`    | the `calimero:app/app` world over `HostCore`                      |
//! | `compute`     | the `calimero:app/compute` world (job nodes)                      |
//! | `wasi`        | WASI: clocks, randomness, stdout/stderr into the app log          |
//! | `http`        | `wasi:http` over bounded in-memory bodies                         |
//! | `fuel`        | host calls paying fuel where they happen                          |
//! | `errors`      | how a failed run becomes one `TrapKind`                           |
//! | `cache`       | the authenticated on-disk cache of compiled components            |
//! | `run`         | the compute-run setup a job node and `meroctl` share              |
//!
//! Spec: [One run](https://calimero-network.github.io/core/protocol/execution/#one-run),
//! [Limits](https://calimero-network.github.io/core/protocol/limits/).
//! Crate guide: [`crates/app-engine-wasmtime/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/app-engine-wasmtime/AGENTS.md).

use std::time::Duration;

mod bindings;
mod cache;
mod compute;
mod config;
mod engine;
mod errors;
mod fuel;
mod http;
mod imports;
mod invoke;
mod run;
mod store;
mod wasi;

pub use cache::{CacheSweep, CACHE_SWEEP_GRACE};
pub use calimero_app_wit::MAX_RANDOM_BYTES_PER_CALL;
pub use config::SLOT_RESERVATION_BYTES;
pub use engine::WasmtimeEngine;
pub use errors::{CANCELLED, WALL_CLOCK_EXCEEDED};
pub use invoke::{PhaseObserver, RunPhase};
pub use run::{ending_of, measure, ComputeRun, Ending, Measured, Reason, THREAD_CPU};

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
/// How often the ticker thread advances the engine's epoch.
pub const EPOCH_TICK: Duration = Duration::from_millis(10);

/// The world an engine runs: replicas and job nodes never share one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum World {
    /// `calimero:app/app`: replicas run apps' calls, views, actions and timers.
    App,
    /// `calimero:app/compute`: job nodes run compute components.
    Compute,
}

impl World {
    /// How an error message names the world.
    const fn name(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Compute => "compute",
        }
    }
}
