//! `storage.*`, `range.*` and `rebuild.*`: the run's reads and writes of its app's state.
//!
//! Writes go to the run's [`Overlay`](crate::overlay::Overlay); reads see the overlay over
//! the committed [`StateView`](crate::StateView). Every key the guest names is an app key;
//! the host stores it as `stored_key(GENERATION, key)`.
//! Spec: [Storage](https://calimero-network.github.io/core/protocol/execution/#storage).

use calimero_cbor::Value;

use super::run_limit::{RunLimit, MAX_RUN_BYTES};
use super::{HostCore, ATTEMPT_OVER, STATE_UNAVAILABLE};
use crate::fuel::{per_byte, FUEL_HOST_CALL, FUEL_PER_RANGE_ENTRY, FUEL_STATE_ACCESS};
use crate::overlay::Cursor;
use crate::read_set::CursorRead;
use crate::state::{stored_key, KeyValue, ReadFault, GENERATION};
use crate::types::{HostDenied, InvocationKind};

/// Bytes of an app key (before the generation prefix). Values have no separate cap:
/// [`super::run_limit::MAX_RUN_BYTES`] bounds them as they are written.
pub const MAX_KEY_BYTES: usize = 1_024;
/// Entries one `range_next` returns at most.
pub const MAX_RANGE_BATCH: u32 = 1_000;
/// Bytes of keys and values one `range_next` returns at most, past its first entry (which
/// is always returned, so a cursor never stalls). The host gathers a batch before the
/// guest sees it, so without it 1,000 values of about 1 MiB each (a value is bounded only
/// by `MAX_RUN_BYTES` as it is written) would make the host hold about 1 GiB for one
/// call, far past the 64 MiB a guest can take. 4 MiB stays well below that.
pub const MAX_RANGE_BATCH_BYTES: usize = 4 * 1024 * 1024;
/// Range cursors one run may hold open at once.
pub const MAX_OPEN_CURSORS: usize = 1_024;

/// Bytes of the generation prefix on every stored key.
const GENERATION_PREFIX: usize = 8;

/// A range cursor handed to the guest; the WIT `cursor` resource maps onto it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CursorId(pub u32);

impl HostCore {
    /// The current value of `key`: the run's own latest write, else the committed state.
    pub fn storage_get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, HostDenied> {
        self.burn_bytes(key.len());
        self.may_read()?;
        check_key(key)?;
        let key = stored_key(GENERATION, key);
        self.note(|set| set.key(&key));
        let value = self.current(&key)?;
        self.burn_call(FUEL_STATE_ACCESS, value.as_ref().map_or(0, Vec::len));
        Ok(value)
    }

    /// Sets `key` to `value`. A write past [`super::run_limit::MAX_WRITES`] or
    /// [`super::run_limit::MAX_RUN_BYTES`] is the inner [`RunLimit`] (WIT `put-checked`);
    /// every other refusal is the outer `HostDenied`. The bytes it was handed are owed even
    /// when it is refused.
    pub fn storage_put(
        &mut self,
        key: &[u8],
        value: &[u8],
    ) -> Result<Result<(), RunLimit>, HostDenied> {
        let bytes = key.len().saturating_add(value.len());
        self.burn_bytes(bytes);
        self.check_write(key)?;
        // An attempt leaves a value no run may write to the run made in full.
        if value.len() > MAX_RUN_BYTES {
            self.begin_heavy_call()?;
        }
        // Judged before the value is decoded, counted only once its files are known.
        let total = match self.count_write().and_then(|()| self.total_with(bytes)) {
            Ok(total) => total,
            Err(limit) => return Ok(Err(limit)),
        };
        self.check_blob_refs(value)?;
        self.run_bytes = total;
        self.burn(FUEL_STATE_ACCESS);
        self.commit_write(stored_key(GENERATION, key), Some(value.to_vec()));
        Ok(Ok(()))
    }

    /// Removes `key`; limits and fuel as [`HostCore::storage_put`].
    pub fn storage_delete(&mut self, key: &[u8]) -> Result<Result<(), RunLimit>, HostDenied> {
        self.burn_bytes(key.len());
        self.check_write(key)?;
        if let Err(limit) = self.admit_write(key.len()) {
            return Ok(Err(limit));
        }
        self.burn(FUEL_STATE_ACCESS);
        self.commit_write(stored_key(GENERATION, key), None);
        Ok(Ok(()))
    }

    /// Adds `delta` to the deterministic CBOR integer at `key` (absent is 0) without the
    /// guest reading it. One write; a non-integer value or an overflow is refused;
    /// limits and fuel as [`HostCore::storage_put`].
    pub fn storage_add(
        &mut self,
        key: &[u8],
        delta: i64,
    ) -> Result<Result<(), RunLimit>, HostDenied> {
        self.burn_bytes(key.len());
        self.check_write(key)?;
        if let Err(limit) = self.count_write() {
            return Ok(Err(limit));
        }
        let stored = stored_key(GENERATION, key);
        let current = match self.current(&stored)? {
            None => 0,
            Some(bytes) => cbor_integer(&bytes)?,
        };
        let sum = current + i128::from(delta);
        if !calimero_cbor::fits_integer(sum) {
            return Err(HostDenied::new("storage.add overflows a CBOR integer"));
        }
        let value = calimero_cbor::to_vec(&sum)
            .map_err(|e| HostDenied::new(format!("storage.add encode: {e}")))?;
        if let Err(limit) = self.charge(key.len().saturating_add(value.len())) {
            return Ok(Err(limit));
        }
        self.burn_call(FUEL_STATE_ACCESS, value.len());
        self.commit_write(stored, Some(value));
        Ok(Ok(()))
    }

    /// Opens a cursor over `[start, end)` (an empty `end` is the end of the keyspace). It
    /// reads the state as of opening: committed state plus the writes made before now.
    pub fn range_open(
        &mut self,
        start: &[u8],
        end: &[u8],
        reverse: bool,
    ) -> Result<CursorId, HostDenied> {
        self.burn_bytes(start.len().saturating_add(end.len()));
        self.may_read()?;
        check_key(start)?;
        check_key(end)?;
        if self.cursors.len() >= MAX_OPEN_CURSORS {
            return Err(HostDenied::new("too many open cursors"));
        }
        self.burn(FUEL_STATE_ACCESS);
        let start = stored_key(GENERATION, start);
        let end = if end.is_empty() {
            // The generation's own keyspace ends where the next generation starts.
            GENERATION
                .checked_add(1)
                .map_or_else(Vec::new, |next| stored_key(next, &[]))
        } else {
            stored_key(GENERATION, end)
        };
        let id = self.next_cursor;
        self.next_cursor = self
            .next_cursor
            .checked_add(1)
            .ok_or_else(|| HostDenied::new("cursor ids exhausted"))?;
        if self.read_set.borrow().is_some() {
            let read = CursorRead {
                start: start.clone(),
                end: end.clone(),
                reverse,
                last: None,
                exhausted: false,
            };
            let _ = self.cursor_reads.insert(id, read);
        }
        let _ = self
            .cursors
            .insert(id, Cursor::new(start, end, reverse, self.overlay.seq()));
        Ok(CursorId(id))
    }

    /// The next entries of a cursor, at most `max` (capped at `MAX_RANGE_BATCH`) and, past
    /// the first, at most `MAX_RANGE_BATCH_BYTES` of keys and values, with keys as the guest
    /// wrote them. A shorter batch is not the end: only an empty list is.
    pub fn range_next(&mut self, id: CursorId, max: u32) -> Result<Vec<KeyValue>, HostDenied> {
        let Some(cursor) = self.cursors.get_mut(&id.0) else {
            return Err(HostDenied::new("unknown cursor"));
        };
        let max = max.min(MAX_RANGE_BATCH) as usize;
        let batch = cursor.next_batch(
            (&*self.state, self.attempt.is_some()),
            &self.overlay,
            max,
            MAX_RANGE_BATCH_BYTES,
            &mut self.peak_buffered,
        );
        let batch = batch.map_err(|fault| self.unreadable(fault))?;
        if let Some(read) = self.cursor_reads.get_mut(&id.0) {
            match batch.last() {
                Some((last, _)) => read.last = Some(last.clone()),
                // Only an empty batch is the end.
                None if max > 0 => read.exhausted = true,
                None => {}
            }
        }
        let bytes = batch.iter().fold(0usize, |n, (k, v)| {
            n.saturating_add(k.len()).saturating_add(v.len())
        });
        self.burn(
            FUEL_STATE_ACCESS
                .saturating_add(FUEL_PER_RANGE_ENTRY.saturating_mul(batch.len() as u64))
                .saturating_add(per_byte(bytes)),
        );
        Ok(batch
            .into_iter()
            .map(|(key, value)| (key[GENERATION_PREFIX..].to_vec(), value))
            .collect())
    }

    /// Drops a cursor (the WIT resource's destructor). Unknown ids are ignored.
    pub fn range_close(&mut self, id: CursorId) {
        // A resource's drop is not wrapped by the engine: its base is owed here.
        self.burn(FUEL_HOST_CALL);
        let _ = self.cursors.remove(&id.0);
        if let Some(read) = self.cursor_reads.remove(&id.0) {
            if let Some(set) = self.read_set.get_mut().as_mut() {
                read.close(set);
            }
        }
    }

    // --- rebuild: refused, migrations are not enabled ----------------------------------

    pub fn rebuild_get(&self, _key: &[u8]) -> Result<Option<Vec<u8>>, HostDenied> {
        Err(self.rebuild_denied())
    }

    pub fn rebuild_put(
        &mut self,
        _key: &[u8],
        _value: &[u8],
    ) -> Result<Result<(), RunLimit>, HostDenied> {
        Err(self.rebuild_denied())
    }

    pub fn rebuild_delete(&mut self, _key: &[u8]) -> Result<Result<(), RunLimit>, HostDenied> {
        Err(self.rebuild_denied())
    }

    pub fn rebuild_add(
        &mut self,
        _key: &[u8],
        _delta: i64,
    ) -> Result<Result<(), RunLimit>, HostDenied> {
        Err(self.rebuild_denied())
    }

    pub fn rebuild_range(
        &mut self,
        _start: &[u8],
        _end: &[u8],
        _reverse: bool,
    ) -> Result<CursorId, HostDenied> {
        Err(self.rebuild_denied())
    }

    fn rebuild_denied(&self) -> HostDenied {
        if self.inv.kind == InvocationKind::Migrate {
            HostDenied::new("migrations are not enabled")
        } else {
            HostDenied::new("rebuild is only available while migrating")
        }
    }

    // --- policy ------------------------------------------------------------------------

    /// State reads: everything but actions, which read through views.
    fn may_read(&self) -> Result<(), HostDenied> {
        if self.inv.kind == InvocationKind::Action {
            return Err(self.denied("storage"));
        }
        Ok(())
    }

    /// The policy gate for `put`, `delete` and `add`: the kind may write and the key fits.
    fn check_write(&self, key: &[u8]) -> Result<(), HostDenied> {
        if !self.is_logged_write() {
            return Err(self.denied("storage writes"));
        }
        check_key(key)
    }

    /// Counts a write of `bytes` against both run limits, or refuses it.
    fn admit_write(&mut self, bytes: usize) -> Result<(), RunLimit> {
        self.count_write()?;
        self.charge(bytes)
    }

    /// Keeps a write (`None` deletes) in the overlay and counts it.
    fn commit_write(&mut self, stored: Vec<u8>, value: Option<Vec<u8>>) {
        match value {
            Some(value) => self.overlay.put(stored, value),
            None => self.overlay.delete(stored),
        }
        self.writes += 1;
    }

    /// The current value of a stored key: the overlay, then the committed state.
    fn current(&self, key: &[u8]) -> Result<Option<Vec<u8>>, HostDenied> {
        match self.overlay.get(key) {
            Some(slot) => Ok(slot.map(<[u8]>::to_vec)),
            None => (self.state.get(key, self.attempt.is_some())).map_err(|f| self.unreadable(f)),
        }
    }

    /// Ends the run on a read the state could not answer: it is never an absent key. An attempt
    /// that needs the disk leaves the read to the run made in full.
    fn unreadable(&self, fault: ReadFault) -> HostDenied {
        match fault {
            ReadFault::NotCached => HostDenied::new(ATTEMPT_OVER),
            ReadFault::Failed => {
                self.state_unavailable.set(true);
                HostDenied::new(STATE_UNAVAILABLE)
            }
        }
    }
}

/// Refuses an app key over [`MAX_KEY_BYTES`].
fn check_key(key: &[u8]) -> Result<(), HostDenied> {
    if key.len() > MAX_KEY_BYTES {
        return Err(HostDenied::new("key longer than 1 KiB"));
    }
    Ok(())
}

/// The value of a deterministic (shortest-form, single-item) CBOR integer.
fn cbor_integer(bytes: &[u8]) -> Result<i128, HostDenied> {
    let not_integer = || HostDenied::new("storage.add on a value that is not a CBOR integer");
    let value: Value = calimero_cbor::from_slice(bytes).map_err(|_| not_integer())?;
    let Value::Integer(int) = value else {
        return Err(not_integer());
    };
    if !calimero_cbor::fits_integer(int) {
        return Err(not_integer());
    }
    let canonical = calimero_cbor::to_vec(&int).map_err(|_| not_integer())?;
    if canonical != bytes {
        return Err(not_integer());
    }
    Ok(int)
}
