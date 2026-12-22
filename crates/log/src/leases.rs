//! Leases on snapshot files: whoever reads one holds a [`SnapshotLease`], and a file no group
//! serves any more is deleted once the last lease on it ends, never under a reader.
//!
//! Spec: [Storage](https://calimero-network.github.io/core/protocol/storage/)

use std::collections::HashMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

/// How many snapshot files a node seals at once for followers that wait for one.
pub(crate) const MAX_SEALS: usize = 2;

/// A snapshot file in use. A clone is another lease on the same file.
#[derive(Clone, Debug)]
pub struct SnapshotLease(Arc<Held>);

#[derive(Debug)]
struct Held {
    path: PathBuf,
    /// Its group's record names it: it outlives its leases, and the process.
    served: Arc<AtomicBool>,
}

impl Drop for Held {
    fn drop(&mut self) {
        if !self.served.load(Ordering::Acquire) {
            let _removed = std::fs::remove_file(&self.path);
        }
    }
}

impl SnapshotLease {
    /// Its group's record names the file now ([`Leases::retire`] ends that).
    pub(crate) fn serve(&self) {
        self.0.served.store(true, Ordering::Release);
    }
}

impl Deref for SnapshotLease {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0.path
    }
}

impl AsRef<Path> for SnapshotLease {
    fn as_ref(&self) -> &Path {
        self
    }
}

/// The leases on one node's snapshot files, by path.
#[derive(Default)]
pub(crate) struct Leases(Mutex<HashMap<PathBuf, Leased>>);

struct Leased {
    held: Weak<Held>,
    served: Arc<AtomicBool>,
}

impl Leases {
    /// A lease on a file about to be written: deleted with its last lease unless it is served.
    pub(crate) fn create(&self, path: PathBuf) -> SnapshotLease {
        Self::add(&mut self.lock(), path, false)
    }

    /// A lease on the file at `path`, which a group's record names; `None` when it is gone.
    pub(crate) fn served(&self, path: PathBuf) -> Option<SnapshotLease> {
        let mut leases = self.lock();
        let known = leases.get(&path);
        if let Some(held) = known.and_then(|l| l.held.upgrade()) {
            return path.exists().then_some(SnapshotLease(held));
        }
        // Retired, its last lease just ended: it is being deleted.
        if known.is_some_and(|l| !l.served.load(Ordering::Acquire)) || !path.exists() {
            return None;
        }
        Some(Self::add(&mut leases, path, true))
    }

    /// The file at `path` is no longer the one its group serves: deleted now, or with its last
    /// lease.
    pub(crate) fn retire(&self, path: &Path) {
        let leases = self.lock();
        let held = leases.get(path).and_then(|l| l.held.upgrade());
        match held {
            Some(held) => held.served.store(false, Ordering::Release),
            None => {
                let _removed = std::fs::remove_file(path);
            }
        }
    }

    fn add(leases: &mut HashMap<PathBuf, Leased>, path: PathBuf, served: bool) -> SnapshotLease {
        leases.retain(|path, l| {
            l.held.strong_count() > 0 || (!l.served.load(Ordering::Acquire) && path.exists())
        });
        let served = Arc::new(AtomicBool::new(served));
        let held = Arc::new(Held {
            path: path.clone(),
            served: Arc::clone(&served),
        });
        let leased = Leased {
            held: Arc::downgrade(&held),
            served,
        };
        let _dead = leases.insert(path, leased);
        SnapshotLease(held)
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<PathBuf, Leased>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(leases: &Leases, path: &Path) -> SnapshotLease {
        let file = leases.create(path.to_owned());
        std::fs::write(&file, b"sealed").unwrap();
        file
    }

    #[test]
    fn a_file_goes_with_its_last_lease_unless_it_is_served() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.snap");
        let leases = Leases::default();
        let file = written(&leases, &path);
        let reader = file.clone();
        drop(file);
        assert!(path.exists(), "still read");
        drop(reader);
        assert!(!path.exists());

        let file = written(&leases, &path);
        file.serve();
        drop(file);
        assert!(path.exists(), "served");
        leases.retire(&path);
        assert!(!path.exists(), "no lease on it");
    }

    #[test]
    fn a_retired_file_is_read_to_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.snap");
        let leases = Leases::default();
        std::fs::write(&path, b"a file from before a restart").unwrap();
        let (one, two) = (leases.served(path.clone()), leases.served(path.clone()));
        leases.retire(&path);
        drop(two.unwrap());
        assert!(path.exists(), "the first lease reads the same file");
        drop(one.unwrap());
        assert!(!path.exists());
        assert!(leases.served(path).is_none(), "gone");
    }

    #[test]
    fn a_file_deleted_from_outside_is_not_served() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.snap");
        let leases = Leases::default();
        let file = written(&leases, &path);
        file.serve();
        std::fs::remove_file(&path).unwrap();
        assert!(leases.served(path).is_none());
    }
}
