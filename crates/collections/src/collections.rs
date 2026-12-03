//! Collections over the ordered key-value store. One leader applies every write in log order,
//! so they are plain data structures, not CRDTs; `Text` keeps Fugue's stable character ids
//! for edits typed against a stale view.

mod cell;
mod counter;
mod frozen;
mod map;
mod set;
#[doc(hidden)]
pub mod slots;
mod sorted;
#[doc(hidden)]
pub mod text;
mod vector;

pub use cell::Cell;
pub use counter::Counter;
pub use frozen::{CborSha256, ContentHash, Frozen};
pub use map::UnorderedMap;
pub use set::Set;
pub use slots::{MapValue, UserValue, VecElement};
pub use text::Text;
pub use vector::Vector;

pub use crate::commons::KeyPath;

/// A table or collection that can be a field of an app's state; `#[app::state]` lists each
/// field's [`StateField::KIND`] under `"fields"` in the ABI's `"state"`.
pub trait StateField {
    /// The kind of field, in camelCase: `table`, `unorderedMap`, `counter`, `cell`, ..
    const KIND: &'static str;
    /// The fields the host indexes for full-text search, as a JSON list: a table's
    /// `#[table(search = [..])]`, empty for everything else.
    const SEARCH: &'static str = "[]";
}

/// A collection that can be another collection's value (`UnorderedMap<String, Vector<T>>`):
/// every collection and every [`Table`](crate::Table), as deep as the key length allows.
pub trait Nestable<S: crate::store::Store>: StateField + Sized {
    /// The collection whose keys start at `path`, on `store`. A map calls it with the path of
    /// one of its keys; a state field's collection is at [`KeyPath::root`].
    fn at(path: KeyPath, store: S) -> Self;
}
