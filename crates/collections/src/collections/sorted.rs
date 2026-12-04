//! The ordered reads and bulk removals [`UnorderedMap`](super::UnorderedMap) and
//! [`Set`](super::Set) share.
//!
//! Both keep one entry per key under their own base, `(name, "m", key..)` or
//! `(name, "s", element..)`, and their count at `(name, "n")`. So a page, a prefix, an
//! iterator, a `retain` or a `clear_some` is the same walk over the entries under that base;
//! only how an entry decodes differs, and each type passes its own `decode`.
//!
//! ```text
//!   own base  = (name, "m")                    every entry of the collection
//!   own ++ under                               the entries one read covers:
//!     under = []                                 page, iter_with
//!     under = encode(prefix)                     prefix, prefix_iter      (whole parts)
//!     under = encode_prefix(prefix)              starts_with, ..._iter    (last part a prefix)
//! ```

use crate::commons::{add_count, delete_some, iter_entries, read_page, removed_delta, scan, Entry};
use crate::error::StorageError;
use crate::store::Store;
use crate::table::{FindOpts, Iter, Page, Progress};

/// How a collection decodes one of its entries, its key read after the collection's own base.
pub type Decode<T> = fn(&[u8], Entry) -> Result<T, StorageError>;

/// `opts` without `from` and `to`, which a `starts_with` read does not take: its last part
/// is a prefix of a key part, so no whole part can bound it.
pub fn without_bounds(opts: FindOpts) -> FindOpts {
    FindOpts {
        from: None,
        to: None,
        ..opts
    }
}

/// One page of the entries under `own ++ under`, each decoded against `own`.
pub fn page<S: Store, T>(
    store: &S,
    own: &[u8],
    under: &[u8],
    opts: &FindOpts,
    decode: Decode<T>,
) -> Result<Page<T>, StorageError> {
    let base = [own, under].concat();
    let (entries, next) = read_page(store, &base, opts)?;
    let items = entries
        .into_iter()
        .map(|e| decode(own, e))
        .collect::<Result<_, _>>()?;
    Ok(Page { items, next })
}

/// Every entry under `own ++ under` from `opts` on, through one cursor, each decoded against
/// `own`. `own` is passed as computed, so a key too long fails the first `next`.
pub fn iter<'a, S: Store, T: 'a>(
    store: &'a S,
    own: Result<Vec<u8>, StorageError>,
    under: &[u8],
    opts: &FindOpts,
    decode: Decode<T>,
) -> Iter<'a, T> {
    let own = match own {
        Ok(own) => own,
        Err(e) => return Iter::failed(e),
    };
    let base = [own.as_slice(), under].concat();
    iter_entries(store, &base, opts, move |e| decode(&own, e))
}

/// Delete every entry under `own` that `keep` refuses, as one cursor meets it (the cursor
/// never meets a key again), and move the count at `count` once at the end; returns how many
/// were removed.
///
/// An entry `keep` cannot decode stops the walk: the count still follows what was removed
/// before it, and the error is returned.
pub fn retain<S: Store>(
    store: &mut S,
    own: &[u8],
    count: &[u8],
    mut keep: impl FnMut(Entry) -> Result<bool, StorageError>,
) -> Result<u64, StorageError> {
    let mut removed = 0;
    let mut failed = None;
    for (stored, bytes) in scan(store, own) {
        match keep((stored.clone(), bytes)) {
            Ok(true) => {}
            Ok(false) => {
                store.delete(&stored)?;
                removed += 1;
            }
            Err(e) => {
                failed = Some(e);
                break;
            }
        }
    }
    add_count(store, count, removed_delta(removed))?;
    match failed {
        Some(e) => Err(e),
        None => Ok(removed),
    }
}

/// Delete at most `max` entries under `own`, in key order, and move the count at `count` by
/// one `add`; `done` says whether none is left.
pub fn clear_some<S: Store>(
    store: &mut S,
    own: &[u8],
    count: &[u8],
    max: u64,
) -> Result<Progress, StorageError> {
    let (removed, done) = delete_some(store, own, max)?;
    add_count(store, count, removed_delta(removed))?;
    Ok(Progress { removed, done })
}
