//! What one run's wasmtime store holds, and the limiter that bounds its memory and tables.
//!
//! Spec: [Limits](https://calimero-network.github.io/core/protocol/limits/).

use calimero_app_host::{Budget, HostCore};
use wasmtime::component::ResourceTable;
use wasmtime::ResourceLimiter;
use wasmtime::Store;
use wasmtime::StoreLimits;
use wasmtime::StoreLimitsBuilder;
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi::WasiCtxBuilder;
use wasmtime_wasi::WasiCtxView;
use wasmtime_wasi::WasiView;

use crate::config::WASM_PAGE_BYTES;
use crate::errors::{GrowFailed, GrowRefused};
use crate::http::HttpHeld;
use crate::wasi::{LogPipe, SharedLog};
use crate::{MAX_INSTANCES, MAX_MEMORIES, MAX_RESOURCES, MAX_TABLES, MAX_TABLE_ELEMENTS};

/// A store's data: the host core plus what wasmtime-wasi needs. One per invocation.
pub(crate) struct StoreData {
    pub(crate) host: HostCore,
    /// Host resources the guest holds handles to (streams, pollables, `wasi:http` values).
    pub(crate) table: ResourceTable,
    wasi: WasiCtx,
    pub(crate) limits: Limits,
    /// What the run handed `wasi:http` so far.
    pub(crate) http: HttpHeld,
}

impl StoreData {
    /// The data of one run under `budget`, whose stdout and stderr go to `log`, with at most
    /// `max_memory_bytes` of linear memory whatever the budget asks.
    pub(crate) fn new(
        host: HostCore,
        budget: &Budget,
        log: &SharedLog,
        max_memory_bytes: usize,
    ) -> Self {
        let memory_bytes = (budget.memory_pages as usize)
            .saturating_mul(WASM_PAGE_BYTES)
            .min(max_memory_bytes);
        // wasmtime-wasi denies these by default; they are set so a change of its default can
        // never let a guest open a socket or resolve a name.
        let wasi = WasiCtxBuilder::new()
            .stdout(LogPipe::stdout(log))
            .stderr(LogPipe::stderr(log))
            .allow_tcp(false)
            .allow_udp(false)
            .allow_ip_name_lookup(false)
            .build();
        let mut table = ResourceTable::new();
        table.set_max_capacity(MAX_RESOURCES);
        Self {
            host,
            table,
            wasi,
            limits: Limits::new(memory_bytes),
            http: HttpHeld::default(),
        }
    }

    /// A store of this data with its limiter installed.
    pub(crate) fn into_store(self, engine: &wasmtime::Engine) -> Store<Self> {
        let mut store = Store::new(engine, self);
        store.limiter(|d| &mut d.limits);
        store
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

/// `StoreLimits`, except that a refused growth traps [`GrowRefused`] instead of handing the
/// guest a failed `memory.grow`, so the run ends `Trap(OutOfMemory)`; it also records the
/// peak memory it granted.
pub(crate) struct Limits {
    inner: StoreLimits,
    /// The most linear memory the limiter granted, in bytes.
    pub(crate) peak: usize,
}

impl Limits {
    fn new(memory_bytes: usize) -> Self {
        Self {
            inner: StoreLimitsBuilder::new()
                .memory_size(memory_bytes)
                .table_elements(MAX_TABLE_ELEMENTS)
                .instances(MAX_INSTANCES)
                .memories(MAX_MEMORIES)
                .tables(MAX_TABLES)
                .build(),
            peak: 0,
        }
    }
}

impl ResourceLimiter for Limits {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if !self.inner.memory_growing(current, desired, maximum)? {
            return Err(wasmtime::Error::new(GrowRefused));
        }
        self.peak = self.peak.max(desired);
        Ok(true)
    }

    /// The limiter allowed it but the operating system refused: the node's problem.
    fn memory_grow_failed(&mut self, _error: wasmtime::Error) -> wasmtime::Result<()> {
        Err(wasmtime::Error::new(GrowFailed))
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if !self.inner.table_growing(current, desired, maximum)? {
            return Err(wasmtime::Error::new(GrowRefused));
        }
        Ok(true)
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
