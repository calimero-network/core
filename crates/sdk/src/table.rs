//! Tables with declared indexes, unique constraints and counts (`calimero-collections`'), on
//! the host's store by default. Key layout: [`calimero_collections::table`].

pub use calimero_collections::table::{
    FieldSet, FindOpts, Iter, Page, Progress, Record, DEFAULT_LIMIT, MAX_LIMIT,
};

use crate::store::DefaultStore;

/// A table of `T` records ([`calimero_collections::Table`]), on the host's store by default.
pub type Table<T, S = DefaultStore> = calimero_collections::Table<T, S>;
