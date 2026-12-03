//! Collections over the ordered key-value store. One leader applies every write in log order,
//! so they are plain data structures, not CRDTs; `Text` and `RichText` keep Fugue's stable
//! character ids for edits typed against a stale view.
//!
//! Most of them are `calimero-collections`', named here on the host's store
//! ([`DefaultStore`]); `List`, `PerUser` and `RichText` read the run's environment (ids, the
//! caller) or describe themselves in the ABI, so they live here.

mod list;
mod per_user;
mod rich_text;

pub use calimero_collections::collections::{
    CborSha256, ContentHash, KeyPath, MapValue, Nestable, UserValue, VecElement,
};
pub use list::List;
pub use per_user::PerUser;
pub use rich_text::{Mark, RichText, Span};

use crate::store::DefaultStore;

/// One optional value ([`calimero_collections::Cell`]), on the host's store by default.
pub type Cell<T, S = DefaultStore> = calimero_collections::Cell<T, S>;
/// A counter ([`calimero_collections::Counter`]), on the host's store by default.
pub type Counter<S = DefaultStore> = calimero_collections::Counter<S>;
/// A content-addressed set of values ([`calimero_collections::Frozen`]), on the host's store
/// by default.
pub type Frozen<T, H = CborSha256, S = DefaultStore> = calimero_collections::Frozen<T, H, S>;
/// A set of keys ([`calimero_collections::Set`]), on the host's store by default.
pub type Set<T, S = DefaultStore> = calimero_collections::Set<T, S>;
/// A collaborative text ([`calimero_collections::Text`]), on the host's store by default.
pub type Text<S = DefaultStore> = calimero_collections::Text<S>;
/// A map ordered by key ([`calimero_collections::UnorderedMap`]), on the host's store by
/// default.
pub type UnorderedMap<K, V, S = DefaultStore> = calimero_collections::UnorderedMap<K, V, S>;
/// A vector ([`calimero_collections::Vector`]), on the host's store by default.
pub type Vector<T, S = DefaultStore> = calimero_collections::Vector<T, S>;

// The collections defined here hold, and are held by, the others as values.
calimero_collections::__collection_value! {
    [T, S: crate::store::Store + Clone] List<T, S>,
    [T, S: crate::store::Store + Clone] PerUser<T, S>,
    [S: crate::store::Store + Clone] RichText<S>,
}
