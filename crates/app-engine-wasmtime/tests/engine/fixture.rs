//! The engines, budgets and host cores the engine tests run on.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use calimero_app_engine_wasmtime::WasmtimeEngine;
use calimero_app_host::{
    Budget, Caller, ComputeCtx, Engine, HostCore, Invocation, InvocationKind, Outcome, Prepared,
};
use tempfile::TempDir;

use crate::common::{self, guest, host, TestDirectory, ENTRY_TS_MS};

/// A replica engine over a cache directory of its own.
pub struct Fixture {
    pub engine: WasmtimeEngine,
    pub cache: TempDir,
}

impl Fixture {
    pub fn new() -> Self {
        let cache = tempfile::tempdir().expect("tempdir");
        let engine = common::engine(cache.path());
        Self { engine, cache }
    }

    /// The guest `name`, prepared.
    pub fn prepare(&self, name: &str) -> Prepared {
        prepare_on(&self.engine, name)
    }

    /// A call of `method` with `args`, on a call's default budget.
    pub fn call(&self, app: &Prepared, method: &str, args: &[u8]) -> Outcome {
        let host = host(InvocationKind::Call, method, args);
        self.engine.invoke(app, host, Budget::call())
    }

    /// A view of `method` with `args`, on a view's default budget.
    pub fn view(&self, app: &Prepared, method: &str, args: &[u8]) -> Outcome {
        let host = host(InvocationKind::View, method, args);
        self.engine.invoke(app, host, Budget::view())
    }
}

/// The guest `name` prepared on `engine`.
pub fn prepare_on(engine: &WasmtimeEngine, name: &str) -> Prepared {
    engine
        .prepare(&format!("{name}-hash"), &guest(name))
        .unwrap_or_else(|e| panic!("prepare {name}: {e}"))
}

/// A call's budget with room for megabytes of work in unoptimized wasm, far over a call's
/// default fuel.
pub fn heavy() -> Budget {
    Budget {
        fuel: 20_000_000_000,
        wall_clock: Duration::from_secs(60),
        ..Budget::call()
    }
}

/// A budget with all the fuel there is and `wall_clock`, so only the clock ends the run.
pub fn wall_only(wall_clock: Duration) -> Budget {
    Budget {
        fuel: u64::MAX,
        wall_clock,
        ..Budget::call()
    }
}

/// The 1.25 MiB pattern the `files` guest's `write` writes.
pub fn file_pattern() -> Vec<u8> {
    (0..1024 * 1024 + 256 * 1024)
        .map(|i| (i % 251) as u8)
        .collect()
}

/// A job node's engine.
pub fn compute_engine() -> WasmtimeEngine {
    WasmtimeEngine::for_compute().expect("compute engine")
}

/// Compute run `run-1` of `method`, drawing from `seed`.
pub fn compute_invocation(method: &str, seed: u8) -> Invocation {
    Invocation {
        kind: InvocationKind::Action,
        method: method.to_owned(),
        args: b"{}".to_vec(),
        caller: Caller::System,
        entry_ts_ms: ENTRY_TS_MS,
        id_term: 0,
        id_seq: 0,
        seed: [seed; 32],
        timer: None,
        compute: Some(ComputeCtx {
            run_id: "run-1".to_owned(),
            owner: "owner".to_owned(),
            inputs: Vec::new(),
        }),
    }
}

/// The host core of a compute run, which holds no state.
pub fn compute_host_of(inv: Invocation) -> HostCore {
    HostCore::new(
        "app-1",
        Arc::new(BTreeMap::<Vec<u8>, Vec<u8>>::new()),
        0,
        inv,
        Arc::new(TestDirectory::default()),
    )
    .expect("valid invocation")
}

/// The host core of compute run `run-1` of `method`, drawing from `seed`.
pub fn compute_host(method: &str, seed: u8) -> HostCore {
    compute_host_of(compute_invocation(method, seed))
}

/// A compute run's budget: 64 MiB of memory, room for real work.
pub fn compute_budget() -> Budget {
    Budget {
        fuel: 20_000_000_000,
        wall_clock: Duration::from_secs(30),
        memory_pages: 1_024,
    }
}
