//! The ordered key-value store the SDK runs on ([`DefaultStore`]): `HostStore` in the guest
//! (wasm32 only), [`MemStore`] in tests. The trait, the in-memory store and the limits are
//! `calimero-collections`'.

#[cfg(target_arch = "wasm32")]
#[cfg_attr(calimero_compute, path = "store/host_denied.rs")]
mod host;

pub use calimero_collections::store::{
    check_key, MemStore, RangeCursor, Store, MAX_KEY_BYTES, MAX_RANGE_BATCH, MAX_RUN_BYTES,
    MAX_RUN_WRITES, MAX_SDK_KEY_BYTES,
};

#[cfg(target_arch = "wasm32")]
pub use host::HostStore;

/// The store tables and collections use when none is given.
#[cfg(target_arch = "wasm32")]
pub type DefaultStore = HostStore;
/// The store tables and collections use when none is given.
#[cfg(not(target_arch = "wasm32"))]
pub type DefaultStore = MemStore;
