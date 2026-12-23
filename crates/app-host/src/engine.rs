//! The engine contract: engines run components, the host core decides everything else.

use std::any::Any;
use std::sync::Arc;

use thiserror::Error;

use crate::abi::Abi;
use crate::core::HostCore;
use crate::types::{Budget, Outcome};

/// Why a component can't be prepared.
#[derive(Debug, Error)]
pub enum PrepareError {
    /// The component imports an interface outside the world and the refusing WASI stubs
    /// (`wasi:cli` stdin, exit and terminal interfaces, `wasi:filesystem` types and preopens).
    #[error("forbidden import: {0}")]
    ForbiddenImport(String),
    /// The component carries no `calimero:abi` section.
    #[error("component has no calimero:abi section")]
    NoAbi,
    /// A known ABI key holds a value of the wrong shape.
    #[error("bad abi: {0}")]
    BadAbi(String),
    /// The ABI has no `abiVersion`.
    #[error("abi has no abiVersion")]
    MissingAbiVersion,
    /// The ABI's `abiVersion` is not in `SUPPORTED_ABI_VERSIONS`.
    #[error("unsupported abiVersion {0}")]
    UnsupportedAbiVersion(u64),
    /// The engine refused or failed to compile the component.
    #[error("compile failed: {0}")]
    Compile(String),
}

/// A validated, compiled component, ready for fresh instances.
#[derive(Clone)]
pub struct Prepared {
    /// The bundle hash it was prepared from.
    pub hash: String,
    /// Shared, not copied: every run of the component reads the one ABI.
    pub abi: Arc<Abi>,
    /// Engine-specific compiled form; only the engine that made it downcasts it.
    pub inner: Arc<dyn Any + Send + Sync>,
}

/// One per engine, shared by every app. Knows nothing about Raft, identity or policy:
/// every host call goes through `host`, and the outcome comes from `HostCore::finish`.
pub trait Engine: Send + Sync {
    /// Validate the component's imports against the world, read its ABI and compile it.
    fn prepare(&self, bundle_hash: &str, component: &[u8]) -> Result<Prepared, PrepareError>;

    /// Run `handle` for `host.invocation()` in a fresh instance under `budget`.
    fn invoke(&self, app: &Prepared, host: HostCore, budget: Budget) -> Outcome;
}
