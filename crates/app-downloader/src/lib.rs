//! Fetches a signed release (`.mpk`) by `package@version` from the operator's package
//! registry (the node's `--registry-url`). The bytes come back unverified: the node
//! checks the publisher's signature and every digest before it installs anything.
//!
//! ```text
//! HttpRegistry::new(base)            base checked once: http(s), plain http only if local
//!   .with_header(name, value)        optional, sent with every fetch
//!   .fetch(package, version)         GET {base}/artifacts/{p}/{v}/{p}-{v}.mpk
//!     -> Ok(Some(bytes))             200, body at most MAX_ARTIFACT_BYTES
//!     -> Ok(None)                    404, not published there
//!     -> Err(RegistryStatus | ..)    any other status, unreachable, too large, bad coordinates
//!   .deny_lists()                    GET {base}/api/deny-list
//!     -> Ok(lists)                   2xx {"lists": [...]}, each signed document unverified
//!     -> Err(RegistryStatus | ..)    any other status (404 too), unreachable, another shape
//! ```
//!
//! Spec: [Installing a release](https://calimero-network.github.io/core/protocol/applications/#installing-a-release).
//! Crate guide: [`crates/app-downloader/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/app-downloader/AGENTS.md).

mod artifact;
mod base;
mod registry;
mod status;

pub use registry::HttpRegistry;
pub use status::RegistryStatus;
