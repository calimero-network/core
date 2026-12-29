//! One sync of the write-ahead log at a time, shared by every append that waits for one
//! ([Storage](https://calimero-network.github.io/core/protocol/storage/)).
//!
//! RocksDB runs concurrent `FlushWAL` calls one after another, an fsync each, though the
//! first to start after a write already covers it. Here one blocking-pool thread syncs for
//! the whole node, and the appends it answers hold no thread while they wait.

use std::mem::{replace, take};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use openraft::storage::IOFlushed;

use crate::store::io;
use crate::types::{GroupId, TypeConfig};

/// The appends of one node that wait for a sync.
#[derive(Default)]
pub(crate) struct Flushes(Mutex<Waiting>);

#[derive(Default)]
struct Waiting {
    appends: Vec<Append>,
    /// Whether a [`Flusher`] is at work: it takes `appends` before it stops.
    flushing: bool,
}

struct Append {
    group: GroupId,
    flushed: IOFlushed<TypeConfig>,
}

impl Flushes {
    /// Answer `flushed` from a `sync` that starts after this call, so the caller's write must
    /// have returned. `sync` blocks its thread and gets the groups it is for; it is kept while
    /// anyone waits, so what it owns (the store) stays open that long.
    pub(crate) fn once_synced(
        self: &Arc<Self>,
        group: GroupId,
        flushed: IOFlushed<TypeConfig>,
        sync: impl Fn(&[GroupId]) -> eyre::Result<()> + Send + 'static,
    ) {
        let flushing = {
            let mut waiting = self.lock();
            waiting.appends.push(Append { group, flushed });
            replace(&mut waiting.flushing, true)
        };
        if !flushing {
            let flusher = Flusher {
                flushes: Arc::clone(self),
                sync,
                done: false,
            };
            drop(tokio::task::spawn_blocking(move || flusher.run()));
        }
    }

    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Syncs until nobody waits.
struct Flusher<S> {
    flushes: Arc<Flushes>,
    sync: S,
    /// Set once it has handed the turn on, under the lock.
    done: bool,
}

impl<S: Fn(&[GroupId]) -> eyre::Result<()>> Flusher<S> {
    fn run(mut self) {
        while let Some(appends) = self.next() {
            let groups: Vec<GroupId> = appends.iter().map(|a| a.group).collect();
            // A panic is this sync's failure, not that of the appends behind it.
            let synced = catch_unwind(AssertUnwindSafe(|| (self.sync)(&groups)))
                .unwrap_or_else(|_| Err(eyre::eyre!("the sync panicked")))
                .map_err(|e| e.to_string());
            answer(appends, &synced);
        }
    }

    /// The appends that wait now, or `None` and the turn is over.
    fn next(&mut self) -> Option<Vec<Append>> {
        let mut waiting = self.flushes.lock();
        let appends = take(&mut waiting.appends);
        waiting.flushing = !appends.is_empty();
        self.done = !waiting.flushing;
        waiting.flushing.then_some(appends)
    }
}

impl<S> Drop for Flusher<S> {
    /// A runtime that shuts down may drop the task unrun: fail who waits, and leave the turn free.
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let appends = {
            let mut waiting = self.flushes.lock();
            waiting.flushing = false;
            take(&mut waiting.appends)
        };
        answer(appends, &Err("the node stopped before the sync".to_owned()));
    }
}

fn answer(appends: Vec<Append>, synced: &Result<(), String>) {
    for a in appends {
        a.flushed.io_completed(synced.clone().map_err(io));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::time::Duration;

    use openraft::type_config::alias::OneshotReceiverOf;
    use openraft::type_config::TypeConfigExt;

    use super::*;

    /// Far past what a sync run by hand takes.
    const SOON: Duration = Duration::from_secs(5);

    type Answer = OneshotReceiverOf<TypeConfig, std::io::Result<()>>;
    /// What a sync says as it starts, and where it waits for its result (`None`: it panics).
    type Sync = (Sender<Vec<GroupId>>, Receiver<Option<eyre::Result<()>>>);

    /// A node whose syncs the test runs by hand.
    struct Disk {
        flushes: Arc<Flushes>,
        sync: Arc<Mutex<Sync>>,
        started: Receiver<Vec<GroupId>>,
        results: Sender<Option<eyre::Result<()>>>,
    }

    impl Disk {
        fn new() -> Self {
            let (starts, started) = channel();
            let (results, wait) = channel();
            Self {
                flushes: Arc::default(),
                sync: Arc::new(Mutex::new((starts, wait))),
                started,
                results,
            }
        }

        fn append(&self, group: GroupId) -> Answer {
            let (tx, rx) = TypeConfig::oneshot();
            let sync = Arc::clone(&self.sync);
            self.flushes
                .once_synced(group, IOFlushed::signal(tx), move |groups| {
                    let sync = sync.lock().unwrap_or_else(PoisonError::into_inner);
                    sync.0.send(groups.to_vec()).unwrap();
                    sync.1
                        .recv_timeout(SOON)
                        .unwrap()
                        .expect("a disk that works")
                });
            rx
        }

        /// The groups of the sync that starts next.
        fn starts(&self) -> Vec<GroupId> {
            self.started.recv_timeout(SOON).unwrap()
        }
    }

    async fn answered(append: Answer) -> std::io::Result<()> {
        tokio::time::timeout(SOON, append).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn appends_that_arrive_during_a_sync_share_the_next_one() {
        let disk = Disk::new();
        let first = disk.append(1);
        assert_eq!(disk.starts(), [1]);
        let mut later = [disk.append(2), disk.append(3), disk.append(2)];

        disk.results.send(Some(Ok(()))).unwrap();
        answered(first).await.unwrap();
        assert_eq!(disk.starts(), [2, 3, 2]);
        for append in &mut later {
            assert!(
                append.try_recv().is_err(),
                "answered by a sync that started before its write"
            );
        }

        disk.results.send(Some(Ok(()))).unwrap();
        for append in later {
            answered(append).await.unwrap();
        }
        let next = disk.append(4);
        assert_eq!(disk.starts(), [4], "the thread before it has stopped");
        disk.results.send(Some(Ok(()))).unwrap();
        answered(next).await.unwrap();
    }

    #[tokio::test]
    async fn a_sync_that_fails_or_panics_fails_its_own_appends_alone() {
        for (result, error) in [
            (Some(Err(eyre::eyre!("no disk"))), "no disk"),
            (None, "the sync panicked"),
        ] {
            let disk = Disk::new();
            let first = disk.append(1);
            assert_eq!(disk.starts(), [1]);
            let failed = [disk.append(2), disk.append(3)];
            disk.results.send(Some(Ok(()))).unwrap();
            assert_eq!(disk.starts(), [2, 3]);
            let after = disk.append(4);
            disk.results.send(result).unwrap();
            disk.results.send(Some(Ok(()))).unwrap();

            answered(first).await.unwrap();
            for append in failed {
                assert_eq!(answered(append).await.unwrap_err().to_string(), error);
            }
            answered(after).await.unwrap();
        }
    }

    /// A runtime that has shut down drops what is spawned on it.
    #[test]
    fn a_sync_that_never_runs_fails_its_append_and_the_next_runs() {
        let runtime = || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
        };
        let disk = Disk::new();
        let stopped = runtime();
        let handle = stopped.handle().clone();
        drop(stopped);
        let unsynced = {
            let _on_it = handle.enter();
            disk.append(1)
        };

        runtime().block_on(async {
            let _failed = answered(unsynced).await.unwrap_err();
            let next = disk.append(2);
            assert_eq!(disk.starts(), [2]);
            disk.results.send(Some(Ok(()))).unwrap();
            answered(next).await.unwrap();
        });
    }
}
