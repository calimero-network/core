//! Tables with indexes and the nestable collections over an ordered key-value [`Store`], and
//! the storage encoding they share: order-preserving keys, deterministic CBOR values.
//!
//! Apps use them through `calimero-sdk`, which re-exports every item here over the host's
//! storage; the node keeps its system state in them over its own store.
//!
//! Spec: [Tables & collections](https://calimero-network.github.io/core/build/collections/),
//! [The system group's tables](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-tables).
//! Crate guide: [`crates/collections/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/collections/AGENTS.md).

pub mod collections;
#[doc(hidden)]
pub mod commons;
pub mod encoding;
pub mod error;
#[allow(deprecated)]
pub mod search;
pub mod store;
pub mod table;
#[cfg(test)]
mod test_support;

pub use collections::{
    CborSha256, Cell, ContentHash, Counter, Frozen, KeyPath, MapValue, Nestable, Set, StateField,
    Text, UnorderedMap, UserValue, VecElement, Vector,
};
pub use encoding::key::{FromKey, FromKeyPart, KeyPart, ToKey, ToKeyPart};
pub use error::{RunLimit, StorageError, TableError};
#[allow(deprecated)]
pub use search::{Found, SearchMode, SearchOpts, SearchResults};
pub use store::{MemStore, RangeCursor, Store};
pub use table::{FindOpts, Iter, Page, Progress, Record, Table};
