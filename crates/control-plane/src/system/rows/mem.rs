//! A group's rows in memory ([`MemGroup`]) and an entry's batch over them ([`MemTx`]): what
//! the control plane's tests, property tests and fuzz targets apply the system machine on,
//! with no log engine. Rows commit the way `calimero-log`'s do: a batch's writes reach the
//! group only when it commits.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use super::{GroupRows, RowPairs, RowWrites};

/// The committed rows of one group: plain rows by key, hidden rows by tag and key.
#[derive(Default)]
struct Held {
    plain: BTreeMap<Vec<u8>, Vec<u8>>,
    hidden: BTreeMap<(u8, Vec<u8>), Vec<u8>>,
}

/// One group's committed rows, in memory. Cheap to clone: every clone is the same group.
#[derive(Clone, Default)]
pub struct MemGroup {
    id: u64,
    held: Arc<Mutex<Held>>,
}

impl std::fmt::Debug for MemGroup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MemGroup({})", self.id)
    }
}

impl MemGroup {
    /// An empty group `id`.
    #[must_use]
    pub fn new(id: u64) -> Self {
        Self {
            id,
            held: Arc::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every plain row the group holds, in key order.
    #[must_use]
    pub fn rows(&self) -> RowPairs {
        self.lock()
            .plain
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// Plain row `key`, as committed.
    #[must_use]
    pub fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.lock().plain.get(key).cloned()
    }

    /// A batch over the group: what it writes reaches the group when it commits.
    #[must_use]
    pub fn tx(&self) -> MemTx {
        MemTx {
            group: self.clone(),
            writes: BTreeMap::new(),
            failed: None,
        }
    }
}

impl GroupRows for MemGroup {
    fn group(&self) -> u64 {
        self.id
    }

    fn try_get(&self, key: &[u8]) -> eyre::Result<Option<Vec<u8>>> {
        Ok(self.get(key))
    }

    fn try_get_hidden(&self, tag: u8, key: &[u8]) -> eyre::Result<Option<Vec<u8>>> {
        Ok(self.lock().hidden.get(&(tag, key.to_vec())).cloned())
    }

    fn scan(
        &self,
        from: &[u8],
        f: &mut dyn FnMut(&[u8], &[u8]) -> eyre::Result<bool>,
    ) -> eyre::Result<()> {
        let rows: RowPairs = self
            .lock()
            .plain
            .range(from.to_vec()..)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (k, v) in rows {
            if !f(&k, &v)? {
                break;
            }
        }
        Ok(())
    }

    fn scan_hidden(
        &self,
        tag: u8,
        f: &mut dyn FnMut(&[u8], &[u8]) -> eyre::Result<bool>,
    ) -> eyre::Result<()> {
        let rows: RowPairs = self
            .lock()
            .hidden
            .range((tag, Vec::new())..)
            .take_while(|((t, _), _)| *t == tag)
            .map(|((_, k), v)| (k.clone(), v.clone()))
            .collect();
        for (k, v) in rows {
            if !f(&k, &v)? {
                break;
            }
        }
        Ok(())
    }
}

/// A row a batch writes: plain (`None`) or hidden under a tag.
type RowKey = (Option<u8>, Vec<u8>);

/// One batch of entries over a [`MemGroup`].
#[derive(Debug)]
pub struct MemTx {
    group: MemGroup,
    /// Written since the batch began (`None`: deleted).
    writes: BTreeMap<RowKey, Option<Vec<u8>>>,
    /// Why an entry of the batch stopped the group, if one did.
    failed: Option<String>,
}

impl MemTx {
    /// Whether an entry of the batch stopped the group.
    #[must_use]
    pub const fn failed(&self) -> bool {
        self.failed.is_some()
    }

    /// How many rows the batch writes or deletes.
    #[must_use]
    pub fn written(&self) -> usize {
        self.writes.len()
    }

    /// Hand the batch's writes to the group.
    pub fn commit(self) {
        let mut held = self.group.lock();
        for ((tag, k), v) in self.writes {
            match (tag, v) {
                (None, Some(v)) => {
                    let _prev = held.plain.insert(k, v);
                }
                (None, None) => {
                    let _gone = held.plain.remove(&k);
                }
                (Some(tag), Some(v)) => {
                    let _prev = held.hidden.insert((tag, k), v);
                }
                (Some(tag), None) => {
                    let _gone = held.hidden.remove(&(tag, k));
                }
            }
        }
    }
}

impl RowWrites for MemTx {
    fn put(&mut self, key: Vec<u8>, value: Vec<u8>) {
        let _prev = self.writes.insert((None, key), Some(value));
    }

    fn delete(&mut self, key: Vec<u8>) {
        let _prev = self.writes.insert((None, key), None);
    }

    fn put_hidden(&mut self, tag: u8, key: &[u8], value: &[u8]) {
        let _prev = self
            .writes
            .insert((Some(tag), key.to_vec()), Some(value.to_vec()));
    }

    fn delete_hidden(&mut self, tag: u8, key: &[u8]) {
        let _prev = self.writes.insert((Some(tag), key.to_vec()), None);
    }

    fn fail(&mut self, why: &dyn std::fmt::Display) {
        if self.failed.is_none() {
            self.failed = Some(why.to_string());
        }
    }
}
