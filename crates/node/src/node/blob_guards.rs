//! What keeps a deletion of a blob's bytes from destroying bytes stored again meanwhile: a
//! deletion that was between its checks and its delete when a put of the same id landed gives
//! up.
//!
//! A put and a delete of one id take turns on that id's own lock, held across the disk write;
//! the map of ids is locked only to read and change counts, never across a write, so a check
//! on an async worker never waits for another id's fsync.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[derive(Default)]
struct Slot {
    deletions: u32,
    raced: bool,
    /// Taken by a deletion's delete and by a put racing it, across the disk write.
    turn: Arc<Mutex<()>>,
}

#[derive(Default)]
pub(crate) struct BlobGuards {
    slots: Mutex<HashMap<String, Slot>>,
}

/// A deletion of one id, from before its held checks until it is dropped.
pub(crate) struct Deletion {
    guards: Arc<BlobGuards>,
    id: String,
}

impl BlobGuards {
    fn slots(&self) -> MutexGuard<'_, HashMap<String, Slot>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn begin_deletion(self: &Arc<Self>, id: &str) -> Deletion {
        self.slots().entry(id.to_owned()).or_default().deletions += 1;
        Deletion {
            guards: Arc::clone(self),
            id: id.to_owned(),
        }
    }

    /// Runs the put of `id`, and tells the deletions of `id` in flight that bytes came. Blocks
    /// while a deletion of `id` deletes: run it off the async workers (`node::disk`).
    pub(crate) fn put<T>(&self, id: &str, store: impl FnOnce() -> T) -> T {
        let turn = (self.slots().get(id))
            .filter(|s| s.deletions > 0)
            .map(|s| Arc::clone(&s.turn));
        let _turn = turn.as_deref().map(take_turn);
        if let Some(slot) = self.slots().get_mut(id).filter(|s| s.deletions > 0) {
            slot.raced = true;
        }
        store()
    }

    fn release(&self, id: &str) {
        let mut slots = self.slots();
        let Some(slot) = slots.get_mut(id) else {
            return;
        };
        slot.deletions -= 1;
        if slot.deletions == 0 {
            slot.raced = false;
            let _gone = slots.remove(id);
        }
    }
}

impl Deletion {
    /// Runs `delete` unless a put of the id landed since this deletion began: `None` then.
    /// Blocks while a put of the id racing it writes: run it off the async workers
    /// (`node::disk`).
    pub(crate) fn delete<T>(&self, delete: impl FnOnce() -> T) -> Option<T> {
        // This deletion keeps the id's slot.
        let turn = (self.guards.slots().get(&self.id)).map(|s| Arc::clone(&s.turn));
        let _turn = turn.as_deref().map(take_turn);
        let raced = (self.guards.slots().get(&self.id)).is_some_and(|s| s.raced);
        (!raced).then(delete)
    }
}

fn take_turn(turn: &Mutex<()>) -> MutexGuard<'_, ()> {
    turn.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Drop for Deletion {
    fn drop(&mut self) {
        self.guards.release(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_put_after_a_deletion_began_stops_its_delete() {
        let guards = Arc::new(BlobGuards::default());
        let deletion = guards.begin_deletion("x");
        guards.put("x", || ());
        assert_eq!(deletion.delete(|| "deleted"), None);
    }

    #[test]
    fn a_put_before_a_deletion_began_does_not_stop_it() {
        let guards = Arc::new(BlobGuards::default());
        guards.put("x", || ());
        let deletion = guards.begin_deletion("x");
        assert_eq!(deletion.delete(|| "deleted"), Some("deleted"));
    }

    #[test]
    fn a_put_of_another_id_does_not_stop_a_delete() {
        let guards = Arc::new(BlobGuards::default());
        let deletion = guards.begin_deletion("x");
        guards.put("y", || ());
        assert_eq!(deletion.delete(|| "deleted"), Some("deleted"));
    }

    /// A put waits for a delete of the same id that is writing, then stops none: its bytes land
    /// after the delete. Meanwhile the map of ids is free, as a check on an async worker needs.
    #[test]
    fn a_put_waits_for_a_delete_of_its_id_without_holding_the_others() {
        let guards = Arc::new(BlobGuards::default());
        let deletion = guards.begin_deletion("x");
        let (deleting, writing) = std::sync::mpsc::channel();
        let (finish, finished) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|s| {
            let deletion = &deletion;
            let deleter = s.spawn(move || {
                deletion.delete(|| {
                    deleting.send(()).unwrap();
                    finished.recv().unwrap();
                })
            });
            writing.recv().unwrap();
            let putter = s.spawn(|| guards.put("x", || "stored"));
            // The map is not held by the delete's write: other ids begin deletions meanwhile.
            drop(guards.begin_deletion("y"));
            std::thread::sleep(Duration::from_millis(50));
            assert!(!putter.is_finished(), "the put did not wait for the delete");
            finish.send(()).unwrap();
            assert_eq!(deleter.join().unwrap(), Some(()));
            assert_eq!(putter.join().unwrap(), "stored");
        });
        drop(deletion);
        assert!(guards.slots().is_empty());
    }

    #[test]
    fn a_race_is_forgotten_once_the_deletions_are_over() {
        let guards = Arc::new(BlobGuards::default());
        let first = guards.begin_deletion("x");
        guards.put("x", || ());
        drop(first);
        let second = guards.begin_deletion("x");
        assert_eq!(second.delete(|| "deleted"), Some("deleted"));
    }
}
