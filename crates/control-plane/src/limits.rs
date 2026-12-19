//! The limits the system's rules judge by that other parts of the node share: how many runs a
//! job node takes, how deep an app's `create` references nest, and the compute bounds the app
//! host enforces on a run (the node holds those equal to `calimero-app-host`'s at compile time).
//!
//! Spec: [Limits](https://calimero-network.github.io/core/protocol/limits/).

/// How many compute runs one job node takes at once unless it is started with `--job-slots`.
/// A run holds its slot mostly waiting on its sealed input and output, not on a CPU, and runs
/// scale to one per vCPU, so a 4 vCPU job node takes 8: half a vCPU and 2 GiB of a 16 GiB node
/// each, well above the engine's per-run memory caps.
pub const RUNS_PER_JOB_NODE: usize = 8;

/// Most runs one job node may report taking at once.
pub const MAX_JOB_SLOTS: usize = 64;

/// How deep `create` references may nest: an app, the apps it creates, theirs.
pub const MAX_UNIT_DEPTH: usize = 3;

/// Most fuel a compute method may declare; about the wall cap of CPU at 1 G fuel per second
/// (`crate::limits::MAX_COMPUTE_FUEL`).
pub const MAX_COMPUTE_FUEL: u64 = 1_000_000_000_000;

/// Runs an app may have active (queued or running) at once
/// (`crate::limits::MAX_ACTIVE_RUNS`).
pub const MAX_ACTIVE_RUNS: usize = 64;
