//! Leases on snapshot files: whoever reads one holds a [`SnapshotLease`], and a file no group
//! serves any more is deleted once the last lease on it ends, never under a reader.
//!
//! Spec: [Storage](https://calimero-network.github.io/core/protocol/storage/)

use std::collections::HashMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use tokio::time::Instant;

/// How many snapshot files a node seals at once for followers that wait for one.
pub(crate) const MAX_SEALS: usize = 2;
/// What stays free for the log when a file is sealed beside a usable old one.
pub(crate) const SEAL_RESERVE_BYTES: u64 = 256 * 1024 * 1024;
/// How long a group waits after a seal failed, doubled with each further failure.
const SEAL_RETRY_FIRST: Duration = Duration::from_secs(1);
const SEAL_RETRY_MAX: Duration = Duration::from_secs(60);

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
        if self.served.load(Ordering::Acquire) {
            return;
        }
        let path = std::mem::take(&mut self.path);
        let delete = move || {
            let _removed = std::fs::remove_file(path);
        };
        match tokio::runtime::Handle::try_current() {
            // The last reader may be on an async worker, and a large file takes a while to go.
            Ok(runtime) => drop(runtime.spawn_blocking(delete)),
            Err(_) => delete(),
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
        let held = {
            let mut leases = self.lock();
            let held = leases.get(path).and_then(|l| l.held.upgrade());
            match &held {
                Some(held) => held.served.store(false, Ordering::Release),
                // Noted before it goes, so no one gets a lease on it meanwhile.
                None => {
                    let gone = Leased {
                        held: Weak::new(),
                        served: Arc::default(),
                    };
                    let _dead = leases.insert(path.to_owned(), gone);
                }
            }
            held
        };
        if held.is_none() {
            let _removed = std::fs::remove_file(path);
            if !path.exists() {
                let _noted = self.lock().remove(path);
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

/// When a group may try to seal again after a seal failed.
#[derive(Default)]
pub(crate) struct SealRetry(Mutex<Option<(Instant, Duration)>>);

impl SealRetry {
    pub(crate) fn waits(&self) -> bool {
        self.lock().is_some_and(|(until, _)| Instant::now() < until)
    }

    pub(crate) fn note(&self, failed: bool) {
        let mut retry = self.lock();
        let wait = retry.map_or(SEAL_RETRY_FIRST, |(_, w)| (w * 2).min(SEAL_RETRY_MAX));
        *retry = failed.then(|| (Instant::now() + wait, wait));
    }

    fn lock(&self) -> MutexGuard<'_, Option<(Instant, Duration)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What a group's file has to cover to be sent to a follower, and when one was last sealed for one
/// and at which index.
#[derive(Default)]
pub(crate) struct FreshFrom(Mutex<(u64, Option<(Instant, u64)>)>);

impl FreshFrom {
    pub(crate) fn get(&self) -> u64 {
        self.lock().0
    }

    /// A file sealed for a follower less than `sent_for` ago is sent whatever was written since,
    /// so a group that takes writes faster than it seals still sends one.
    pub(crate) fn set(&self, index: u64, sent_for: Duration) {
        let mut fresh = self.lock();
        let recent = fresh.1.is_some_and(|(at, _)| at.elapsed() < sent_for);
        fresh.0 = if recent { 0 } else { index };
    }

    pub(crate) fn sealed(&self, index: u64) {
        *self.lock() = (0, Some((Instant::now(), index)));
    }

    /// The index of the last file sealed for a follower.
    pub(crate) fn last_sealed(&self) -> Option<u64> {
        self.lock().1.map(|(_, index)| index)
    }

    /// The group is led elsewhere: its file goes, and what was sealed counts no longer.
    pub(crate) fn forget(&self) {
        *self.lock() = (0, None);
    }

    fn lock(&self) -> MutexGuard<'_, (u64, Option<(Instant, u64)>)> {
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

    #[tokio::test(start_paused = true)]
    async fn a_file_sealed_for_a_follower_is_fresh_for_its_time() {
        let (fresh, time) = (FreshFrom::default(), Duration::from_secs(10));
        fresh.set(5, time);
        assert_eq!(fresh.get(), 5);
        fresh.sealed(7);
        assert_eq!(fresh.get(), 0);
        tokio::time::advance(time / 2).await;
        fresh.set(9, time);
        assert_eq!(fresh.get(), 0);
        tokio::time::advance(time / 2).await;
        fresh.set(9, time);
        assert_eq!(fresh.get(), 9);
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

    /// The delete fails, as if it were still running: what stands at the path is a directory.
    #[test]
    fn a_retired_file_gets_no_lease_while_it_goes() {
        let dir = tempfile::tempdir().unwrap();
        let leases = Leases::default();
        leases.retire(dir.path());
        assert!(dir.path().exists());
        assert!(leases.served(dir.path().to_owned()).is_none());
    }

    #[test]
    fn a_file_dropped_on_an_async_worker_goes_on_the_blocking_pool() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.snap");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let there = runtime.block_on(async {
            let _busy = tokio::task::spawn_blocking(move || held.recv());
            drop(written(&Leases::default(), &path));
            let there = path.exists();
            release.send(()).unwrap();
            tokio::task::spawn_blocking(|| ()).await.unwrap();
            there
        });
        assert!(there, "deleted on the worker");
        assert!(!path.exists());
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
