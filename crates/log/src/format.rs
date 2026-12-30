//! The store's format version: one sealed node row, `store-format`, which
//! [`crate::Engine::open`] reads and settles before anything else touches the store.
//!
//! | Format | Written by | Rows |
//! | --- | --- | --- |
//! | 1 | every release since 1.0.0 | every row CBOR (`calimero-cbor`), on the TD's encrypted data disk; node rows and snapshot rows sealed; the system group sharded (root, a tenant group per organization, the session groups), its state and an app group's own records as `calimero-collections` tables |
//!
//! | 2 | a node that keeps records in the order of their keys ([`crate::Config::ordered_tags`]), from its first start so | as 1, and rows of the `state` column under `1 ‖ tag ‖ key` ([`crate::records`]) |
//!
//! A node that keeps none writes format 1, which the release before reads too; a store once
//! marked 2 stays 2. 1.0.0 started the numbering again: the releases before it (1.0.0-rc.N) kept their
//! format, 0 to 8, in the node row `format`, and none of them is read. An empty store
//! (new, or created and never written) takes [`STORE_FORMAT`] at once; any other store is
//! refused ([`OtherStore`]) and the node does not start: one that carries the old `format`
//! row is named as from before 1.0.0 (`PRE_1_0_ROW`), and a release never reads what a
//! later one wrote.
//!
//! Changing the shape of any row (a column's key layout, a value's encoding, a machine's
//! rows) raises [`STORE_FORMAT`] and keeps a reader for the format before
//! ([Compatibility](https://calimero-network.github.io/core/operate/compatibility/),
//! "Changing a stored format"); with no step to bring old rows forward it is a hard
//! cutover, declared by a breaking PR (`!` in its title), `.github/upgrade-from` and mdma's
//! release compatibility table before it ships (docs: protocol/storage, "Format versions").
//! Snapshots carry rows too: a change to a snapshot row raises [`crate::SNAPSHOT_FORMAT`].

use crate::store::Db;

/// The latest store format this release writes; it reads format 1 too.
/// Spec: [Changing a stored format](https://calimero-network.github.io/core/operate/compatibility/#changing-a-stored-format)
pub const STORE_FORMAT: u32 = 2;

/// The format of a store that holds no ordered row, which a node that keeps none writes.
pub(crate) const HIDDEN_FORMAT: u32 = 1;

/// The node row the format is kept in.
pub(crate) const ROW: &str = "store-format";

/// The node row the releases before 1.0.0 kept their format in (0 to 8): a store that holds
/// it is from before 1.0.0's cutover, never read.
pub(crate) const PRE_1_0_ROW: &str = "format";

/// What opening found, for the log line [`crate::Engine::open`] writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settled {
    /// The store was empty and is now marked.
    Created,
    /// The store was already in a format this node writes.
    Current,
    /// The store was in format 1 and is now marked [`STORE_FORMAT`]: each group's rows
    /// follow as it opens.
    Raised,
}

/// The store is in another format than this release reads: `found` is its marker (`None`:
/// a store with rows and no marker), `pre_1_0` that it carries a release-candidate's marker
/// instead (that marker's value, if it reads).
#[derive(Debug, thiserror::Error)]
#[error(
    "{}",
    if let Some(old) = pre_1_0 {
        format!(
            "the store is from a release before 1.0.0 (its format {}), and 1.0.0 was a hard \
             cutover that reads no earlier store: start the node on a new data directory and \
             recreate the cluster",
            old.map_or_else(|| "unknown".to_owned(), |f| f.to_string())
        )
    } else if found.is_some_and(|f| f > STORE_FORMAT) {
        format!(
            "the store is in format {}, which a later release wrote, and this release reads \
             format {STORE_FORMAT} at most: a node rolls forward only, so run that release or a \
             later one",
            found.unwrap_or_default()
        )
    } else {
        format!(
            "the store holds rows but no format marker, and this release reads format \
             {HIDDEN_FORMAT} and {STORE_FORMAT} only: start the node on a new data directory (the cluster's data \
             comes back from a peer)"
        )
    }
)]
pub struct OtherStore {
    pub found: Option<u32>,
    pub pre_1_0: Option<Option<u32>>,
}

/// The store's format: its marker, `None` when it has none (format 0, or empty).
pub(crate) fn marked(db: &Db) -> eyre::Result<Option<u32>> {
    db.get_sealed_meta(ROW).map_err(|e| {
        eyre::eyre!(
            "the store's format row does not open ({e}): the store is sealed under another \
             key, or damaged"
        )
    })
}

/// Read the store's format: mark an empty store, or one that is to hold its first ordered row,
/// and refuse one in a format this release does not read.
pub(crate) fn settle(db: &Db) -> eyre::Result<Settled> {
    let writes = if db.ordered_tags.is_empty() {
        HIDDEN_FORMAT
    } else {
        STORE_FORMAT
    };
    match marked(db)? {
        Some(HIDDEN_FORMAT) if writes > HIDDEN_FORMAT => {
            db.put_sealed_meta(ROW, &writes)?;
            Ok(Settled::Raised)
        }
        Some(HIDDEN_FORMAT | STORE_FORMAT) => Ok(Settled::Current),
        None if db.is_empty()? => {
            db.put_sealed_meta(ROW, &writes)?;
            Ok(Settled::Created)
        }
        found => {
            let pre_1_0 = db
                .has_sealed_meta(PRE_1_0_ROW)?
                .then(|| db.get_sealed_meta::<u32>(PRE_1_0_ROW).ok().flatten());
            Err(OtherStore { found, pre_1_0 }.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::NODE_ROWS;

    const KEY: [u8; 32] = [1; 32];

    #[test]
    fn a_new_store_takes_the_current_format() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &KEY).unwrap();
        assert_eq!(settle(&db).unwrap(), Settled::Created);
        assert_eq!(marked(&db).unwrap(), Some(HIDDEN_FORMAT));
        assert_eq!(settle(&db).unwrap(), Settled::Current, "marked once");
    }

    /// 1.0.0 is a hard cutover: a store from a release candidate (its `format` row, 0 to 8)
    /// is refused as such and left as it was; so is one with rows and no marker, and one a
    /// later release wrote.
    #[test]
    fn any_other_store_is_refused_and_left_as_it_was() {
        for (old, found, says) in [
            (Some(8), None, "before 1.0.0"),
            (Some(1), None, "before 1.0.0"),
            (Some(0), None, "before 1.0.0"),
            (None, None, "no format marker"),
            (None, Some(STORE_FORMAT + 1), "rolls forward only"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let db = Db::open(dir.path(), &KEY).unwrap();
            db.put_meta(1, "vote", &7_u64).unwrap();
            if let Some(f) = old {
                db.put_sealed_meta(PRE_1_0_ROW, &f).unwrap();
            }
            if let Some(f) = found {
                db.put_sealed_meta(ROW, &f).unwrap();
            }
            let e = settle(&db).unwrap_err();
            let other = e.downcast_ref::<OtherStore>().expect("an OtherStore");
            assert_eq!(other.found, found, "{e}");
            assert_eq!(other.pre_1_0, old.map(Some), "{e}");
            assert!(e.to_string().contains(says), "{old:?} {found:?}: {e}");
            assert_eq!(marked(&db).unwrap(), found, "untouched");
            assert_eq!(db.get_meta::<u64>(1, "vote").unwrap(), Some(7));
        }
    }

    #[test]
    fn a_store_sealed_under_another_key_says_so() {
        let dir = tempfile::tempdir().unwrap();
        settle(&Db::open(dir.path(), &KEY).unwrap()).unwrap();
        let other = Db::open(dir.path(), &[2; 32]).unwrap();
        let e = settle(&other).unwrap_err().to_string();
        assert!(e.contains("sealed under another key"), "{e}");
    }

    /// The marker is a node row: no group, segment listing or blob count sees it.
    #[test]
    fn the_marker_is_no_groups_row() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &KEY).unwrap();
        settle(&db).unwrap();
        let summary = db.summary().unwrap();
        assert_eq!(summary.blobs, 0);
        assert_eq!(
            summary.groups.keys().copied().collect::<Vec<_>>(),
            vec![NODE_ROWS]
        );
        assert!(db.list_segments().unwrap().is_empty());
    }
}
