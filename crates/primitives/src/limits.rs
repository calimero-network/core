//! The size limits a node holds every client and app to, as public constants, so a
//! client sizes its batches and uploads by them instead of copying numbers from the docs
//! ([Limits](https://calimero-network.github.io/core/protocol/limits/)).
//!
//! The node runs on these values: `calimero_node::node::MAX_ARGS_BYTES` is
//! [`MAX_ARGS_BYTES`], and the node's build fails if `calimero_log::MAX_ENTRY_BYTES`,
//! `calimero_node::node::MAX_BLOB_BYTES` or `calimero_sealed::server::MAX_SEALED_BYTES`
//! differs from the constant here. `calimero-client` re-exports this module.

/// The largest call, view or `init` arguments a node runs, as JSON; past it the call is
/// refused `413 ARGS_TOO_LARGE` before anything runs. Well under [`MAX_ENTRY_BYTES`], so the
/// entry that logs a refused run always fits.
pub const MAX_ARGS_BYTES: usize = 512 * 1024;

/// The largest command one log entry carries: everything one call writes (its arguments,
/// writes and events) must fit.
pub const MAX_ENTRY_BYTES: usize = 1024 * 1024;

/// The largest sealed request a node accepts (64 MiB).
pub const MAX_SEALED_BYTES: usize = 64 * 1024 * 1024;

/// The largest blob (an app's file, a package's `.mpk`) a node keeps (47 MiB): it reaches the
/// other nodes base64-encoded inside one sealed request, with 1 MiB left for the rest.
pub const MAX_BLOB_BYTES: usize = (MAX_SEALED_BYTES - (1 << 20)) / 4 * 3;
