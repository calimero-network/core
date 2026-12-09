//! Types shared across the workspace with no other Calimero dependency: the 32-byte ids
//! (`ApplicationId`, `BlobId`, `ContextId`, over [`hash::Hash`]), the outbound HTTPS wire
//! ([`outbound`]), a cluster's governance ([`governance`]), the search vocabulary
//! ([`search`]), the size limits a node holds clients to ([`limits`]) and
//! [`utils::loggable_url`].
//!
//! Spec: [Glossary](https://calimero-network.github.io/core/protocol/glossary/).
//! Crate guide: [`crates/primitives/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/primitives/AGENTS.md).

pub mod application;
pub mod blobs;
pub mod common;
pub mod context;
#[cfg(test)]
#[path = "tests/encoding.rs"]
mod encoding_tests;
pub mod governance;
pub mod hash;
pub mod limits;
pub mod outbound;
pub mod search;
pub mod utils;
