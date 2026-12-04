//! The wasmtime configuration every engine shares, and the replica engine's instance pool.
//!
//! Spec: [Limits](https://calimero-network.github.io/core/protocol/limits/).

use calimero_app_host::DEFAULT_MEMORY_PAGES;
use wasmtime::Config;
use wasmtime::Enabled;
use wasmtime::InstanceAllocationStrategy;
use wasmtime::PoolingAllocationConfig;
use wasmtime::WasmFeatures;

use crate::{MAX_INSTANCES, MAX_MEMORIES, MAX_TABLES, MAX_TABLE_ELEMENTS, MAX_WASM_STACK};

pub(crate) const WASM_PAGE_BYTES: usize = 64 * 1024;
/// Largest memory a pool slot holds: 1,024 pages (64 MiB).
pub(crate) const MAX_MEMORY_BYTES: usize = DEFAULT_MEMORY_PAGES as usize * WASM_PAGE_BYTES;
/// Largest memory a compute run may be given: 65,536 pages (4 GiB), wasm32's whole space.
pub(crate) const COMPUTE_MAX_MEMORY_BYTES: usize = 65_536 * WASM_PAGE_BYTES;

/// Address space each pool slot reserves: wasm32's whole 4 GiB, so with the guard region
/// after it cranelift emits no bounds check on a load or store (under 4 GiB it emits one on
/// every access). Only `MAX_MEMORY_BYTES` of it is ever made accessible; the rest stays
/// `PROT_NONE` and uncommitted. 256 slots reserve about 1 TiB of virtual space.
pub const SLOT_RESERVATION_BYTES: u64 = 1 << 32;
/// Unmapped bytes after each slot: an access whose static offset is under this needs no
/// check either (wasmtime's default, named so the pool's size is all here).
const SLOT_GUARD_BYTES: u64 = 32 << 20;

/// Component instances alive at once across the node; the pool reserves the core instances,
/// memories and tables they may hold.
pub(crate) const POOL_COMPONENT_INSTANCES: u32 = 256;
/// Linear memory a pool slot keeps resident when it is reset for its next instance: the
/// pages a run dirtied up to this size are written back to their initial contents in place
/// (found with `PAGEMAP_SCAN`) instead of being dropped and faulted in again. Bounds the
/// resident memory the pool holds to this much per warm slot (wasmtime keeps up to 100).
const POOL_KEEP_RESIDENT_BYTES: usize = 1 << 20;
/// The same for a slot's tables.
const POOL_TABLE_KEEP_RESIDENT_BYTES: usize = 64 << 10;
/// Slot decommits wasmtime batches into one system call.
const POOL_DECOMMIT_BATCH: usize = 16;

/// Proposals refused at compile time. Several are compiled out with the crate features
/// anyway; naming them keeps the set explicit if a feature is turned back on.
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

/// What every engine shares: fuel, epochs, the stack and the pinned feature set, which is
/// what Rust wasip2 and componentize-js output needs (MVP, bulk memory, reference types,
/// multi-value, SIMD, sign extension, saturating conversions, the component model) and
/// nothing else.
pub(crate) fn base() -> Config {
    let mut config = Config::new();
    let _ = config
        .consume_fuel(true)
        .epoch_interruption(true)
        .max_wasm_stack(MAX_WASM_STACK)
        .wasm_features(DISABLED_FEATURES, false)
        .wasm_component_model(true);
    config
}

/// A job node's engine: on-demand instances (the default) and NaN results canonicalized,
/// so floating point is bit-reproducible across nodes.
pub(crate) fn compute() -> Config {
    let mut config = base();
    let _ = config.cranelift_nan_canonicalization(true);
    config
}

/// A replica engine whose pool holds `instances` component instances and reserves
/// `reservation` bytes per memory slot. The pool's address space is reserved when the engine
/// is made, so a host that cannot give it fails there.
pub(crate) fn pooled(instances: u32, reservation: u64) -> Config {
    let mut pool = PoolingAllocationConfig::default();
    let _ = pool
        .total_component_instances(instances)
        .total_core_instances(instances.saturating_mul(MAX_INSTANCES as u32))
        .total_memories(instances.saturating_mul(MAX_MEMORIES as u32))
        .total_tables(instances.saturating_mul(MAX_TABLES as u32))
        .max_memory_size(MAX_MEMORY_BYTES)
        .table_elements(MAX_TABLE_ELEMENTS)
        // A slot is reset for its next instance by scanning which pages the run dirtied
        // (`PAGEMAP_SCAN`, Linux 6.7+; `Auto` falls back to `madvise` elsewhere) and writing
        // back the first `POOL_KEEP_RESIDENT_BYTES` of them in place rather than dropping
        // them. `benches/guest_memory.rs` (`noop`, the fixed cost of a call): about 21 µs
        // before, about 10 µs after; keeping memory resident without the scan was slower.
        .pagemap_scan(Enabled::Auto)
        .linear_memory_keep_resident(POOL_KEEP_RESIDENT_BYTES)
        .table_keep_resident(POOL_TABLE_KEEP_RESIDENT_BYTES)
        .decommit_batch_size(POOL_DECOMMIT_BATCH);
    let mut config = base();
    let _ = config
        .memory_reservation(reservation)
        .memory_guard_size(SLOT_GUARD_BYTES)
        .allocation_strategy(InstanceAllocationStrategy::Pooling(pool));
    config
}
