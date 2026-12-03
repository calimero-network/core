//! How a failed run becomes one `TrapKind`, and the errors the engine raises itself.
//!
//! Every detail is a fixed text or a trap code, never guest data.
//!
//! Spec: [One run](https://calimero-network.github.io/core/protocol/execution/#one-run).

use std::fmt::Display;

use calimero_app_host::{HostDenied, PrepareError, TrapKind};
use thiserror::Error;
use wasmtime::component::ResourceTableError;
use wasmtime::Error;
use wasmtime::PoolConcurrencyLimitError;
use wasmtime::Trap;
use wasmtime_wasi::I32Exit;

/// The detail of a run that used its whole wall-clock budget (the host core's, which a host
/// call that ends past the deadline answers too).
pub use calimero_app_host::WALL_CLOCK_EXCEEDED;
/// The detail of a run ended by its interrupt flag.
pub const CANCELLED: &str = "cancelled";
/// The detail of a run refused because the node has no instance slot free.
pub(crate) const POOL_EXHAUSTED: &str = "instance pool exhausted";
/// The detail of a run refused because the node could not allocate its instance.
pub(crate) const ALLOCATION_FAILED: &str = "instance allocation failed";
/// The detail of a memory growth the operating system refused.
pub(crate) const MEMORY_UNAVAILABLE: &str = "memory allocation failed";
/// What wasmtime says when a store's instance, memory or table count is exceeded.
const COUNT_LIMIT_PREFIX: &str = "resource limit exceeded";

/// A memory or table growth the store's limits refused; raised by the limiter so it
/// traps instead of handing the guest a failed `memory.grow`.
#[derive(Debug, Error)]
#[error("memory or table limit reached")]
pub(crate) struct GrowRefused;

/// A memory growth the limiter allowed but the operating system refused: the node's problem,
/// not the guest's.
#[derive(Debug, Error)]
#[error("memory allocation failed")]
pub(crate) struct GrowFailed;

/// The interrupt flag of a run was set; raised from the epoch callback.
#[derive(Debug, Error)]
#[error("cancelled")]
pub(crate) struct Cancelled;

/// A panic in host code, caught at the engine boundary: it ends the run as `Fault`,
/// never the node.
#[derive(Debug, Error)]
#[error("host panic")]
pub(crate) struct HostPanic;

/// Where a run failed: building its instance, or running `handle`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Instantiate,
    Call,
}

/// Wraps a policy refusal so it travels through wasmtime as the trap's root cause.
pub(crate) fn denied(refusal: HostDenied) -> Error {
    Error::new(refusal)
}

/// A component that cannot be parsed, compiled or linked.
pub(crate) fn compile_error(error: impl Display) -> PrepareError {
    PrepareError::Compile(error.to_string())
}

/// `wasmtime::Error` is not a `std::error::Error`, so `?` can't lift it into eyre.
pub(crate) fn report(error: Error) -> eyre::Report {
    eyre::eyre!("{error:#}")
}

/// Classifies a failed run. The detail never carries guest arguments, results or
/// account ids: it is the trap code or a fixed text.
///
/// Node load is not the guest's fault: an instance pool with no free slot, or an
/// allocation the OS refused while instantiating or growing memory, is `Unavailable` (not
/// logged, retried with the same key).
pub(crate) fn classify(err: &Error, phase: Phase) -> (TrapKind, String) {
    if let Some(refusal) = err.downcast_ref::<HostDenied>() {
        return (TrapKind::HostDenied, refusal.to_string());
    }
    if let Some(full @ ResourceTableError::Full) = err.downcast_ref::<ResourceTableError>() {
        // The per-store resource cap (`MAX_RESOURCES`) is a host limit, like MAX_WRITES.
        return (TrapKind::HostDenied, full.to_string());
    }
    if err.downcast_ref::<GrowRefused>().is_some() {
        return (TrapKind::OutOfMemory, GrowRefused.to_string());
    }
    if err.downcast_ref::<Cancelled>().is_some() {
        return (TrapKind::Cancelled, CANCELLED.to_owned());
    }
    if err.downcast_ref::<GrowFailed>().is_some() {
        return (TrapKind::Unavailable, MEMORY_UNAVAILABLE.to_owned());
    }
    if err.downcast_ref::<HostPanic>().is_some() {
        return (TrapKind::Fault, HostPanic.to_string());
    }
    if err.downcast_ref::<I32Exit>().is_some() {
        return (TrapKind::Fault, "guest called exit".to_owned());
    }
    if err.downcast_ref::<PoolConcurrencyLimitError>().is_some() {
        return (TrapKind::Unavailable, POOL_EXHAUSTED.to_owned());
    }
    match err.downcast_ref::<Trap>() {
        Some(Trap::OutOfFuel) => return (TrapKind::OutOfFuel, Trap::OutOfFuel.to_string()),
        Some(Trap::Interrupt) => return (TrapKind::Timeout, WALL_CLOCK_EXCEEDED.to_owned()),
        Some(Trap::StackOverflow) => {
            return (TrapKind::StackOverflow, Trap::StackOverflow.to_string())
        }
        Some(trap) => return (TrapKind::Fault, trap.to_string()),
        None => {}
    }
    if phase == Phase::Instantiate {
        if err.downcast_ref::<std::io::Error>().is_some() {
            return (TrapKind::Unavailable, ALLOCATION_FAILED.to_owned());
        }
        if err.to_string().starts_with(COUNT_LIMIT_PREFIX) {
            return (
                TrapKind::OutOfMemory,
                "instance, memory or table count limit".to_owned(),
            );
        }
    }
    (TrapKind::Fault, "guest fault".to_owned())
}

#[cfg(test)]
mod tests;
