//! Idempotency retention, one rule for both executors
//! ([Idempotency](https://calimero-network.github.io/core/protocol/write-path/#idempotency)).
//!
//! Records are kept by time class: a key starting `node:` (one the node gives a
//! call that came without a key, or one a client created for its own retries,
//! `node:c-…`; [`class_of`]) for [`NODE_KEY_TTL_MS`] (10 minutes), a caller's own
//! key for [`IDEMPOTENCY_TTL_MS`] (24 hours). A record expires once the earlier of
//! the newest applied entry's timestamp (timestamps never decrease) and the applying entry's own
//! ([`expiry_now`]) is past its own by that time, never by a node's local clock,
//! so every replica drops the same records: retention runs inside `apply`, on what
//! the log carries. At most [`IDEMPOTENCY_MAX_RECORDS`] (100,000) records per app:
//! past it `node:` records go first, then the oldest caller record ([`expire`]),
//! each entry dropping at most [`EXPIRY_STEP`].
//!
//! The newest [`IDEMPOTENCY_MIN_KEEP`] caller keys and [`NODE_KEY_MIN_KEEP`] node keys of
//! an app are kept whatever their age (an entry stamped by a leader whose clock jumped
//! ahead would otherwise expire acknowledged calls, and their retries would run again).
//!
//! Each executor keeps its records in its own rows (`app::rows::IDEM` and
//! `rows::expiry` for wasmer, `rows::CIDEM` and `rows::corder` for components);
//! this module is the one rule over both.

use calimero_log::StateTx;
use serde::{Deserialize, Serialize};

/// How long a caller's own idempotency key is remembered.
pub const IDEMPOTENCY_TTL_MS: u64 = 24 * 60 * 60 * 1000;

/// Keys the node itself gives a call that came without one, so a retried
/// forward replays instead of running twice, and the prefix of the keys a client
/// creates for its own retries (`node:c-…`). They only need to outlive the
/// retries, so they are kept briefly.
pub const NODE_KEY_PREFIX: &str = "node:";

/// The keys an API key's follow-ups run under (`node:apikey:<keyId>:<index>:<hash>`);
/// a client's own key never starts with it.
pub const FOLLOW_UP_KEY_PREFIX: &str = "node:apikey:";

/// The prefix the API gives a page session's keys, so its saved answers stay apart from the
/// console's; a client's own key never starts with it.
pub const PAGE_KEY_PREFIX: &str = "page:";

/// How long a `node:` key is remembered.
pub const NODE_KEY_TTL_MS: u64 = 10 * 60 * 1000;

/// The newest caller-key records an app always keeps, whatever the timestamps
/// say: expiry reads entry timestamps, and an entry stamped by a leader whose
/// clock jumped ahead would otherwise forget acknowledged calls and run their
/// retries again. Past this many, a record goes once it
/// is also older than its TTL.
pub const IDEMPOTENCY_MIN_KEEP: u64 = 10_000;

/// The same for `node:` keys.
pub const NODE_KEY_MIN_KEEP: u64 = 1_000;

/// The most records one app keeps at all, both classes together, oldest dropped
/// first.
pub const IDEMPOTENCY_MAX_RECORDS: u64 = 100_000;

/// The most records one entry's apply drops (by time and by the cap together: expiry and
/// eviction do a bounded amount of work per entry; what's left carries over to later
/// entries). Each dropped record costs about two reads and two deletes, so an entry does at
/// most ~16k row operations: an apply batch of a few hundred KB and a few milliseconds on
/// every replica. An app holding 1,000,000 records per class drops its ~1.9M records past
/// the cap over about 470 entries, not in one batch. An app in its steady state drops far
/// fewer per entry, so the budget never shows.
pub const EXPIRY_STEP: u64 = 4_096;

/// The keys of one class in the order their records were written, oldest first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ring {
    pub first: u64,
    pub next: u64,
}

impl Ring {
    const fn len(self) -> u64 {
        self.next - self.first
    }
}

/// The class of an idempotency key as the call carried it (not the stored
/// `caller|key`): `1` for a key starting `node:`, `0` for a caller's own key: a
/// key's class is decided by its prefix, read past a page session's [`PAGE_KEY_PREFIX`] only when
/// the entry is marked (`CallEntry::page_key`). A caller's key that merely contains `node:`
/// (`sync-node:42`) is a caller's key.
#[must_use]
pub fn class_of(key: &str, page_key: bool) -> usize {
    let key = key
        .strip_prefix(PAGE_KEY_PREFIX)
        .filter(|_| page_key)
        .unwrap_or(key);
    usize::from(key.starts_with(NODE_KEY_PREFIX))
}

/// How long a record of `class` is kept past its entry's timestamp.
#[must_use]
pub const fn ttl_ms(class: usize) -> u64 {
    if class == 0 {
        IDEMPOTENCY_TTL_MS
    } else {
        NODE_KEY_TTL_MS
    }
}

/// The floors and the cap retention applies; the defaults are the constants above. Tests scale
/// them down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Records kept per class whatever their age (caller, node).
    pub keep: [u64; 2],
    /// Records kept per app at most.
    pub cap: u64,
    /// Records one entry's apply drops at most.
    pub step: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            keep: [IDEMPOTENCY_MIN_KEEP, NODE_KEY_MIN_KEEP],
            cap: IDEMPOTENCY_MAX_RECORDS,
            step: EXPIRY_STEP,
        }
    }
}

/// Where one executor keeps its records: the hidden-row tag of the records, and
/// the row of a class's ring slot.
pub struct Rows {
    pub tag: u8,
    pub ring: fn(u8, u64) -> Vec<u8>,
}

/// The time records expire against when an entry stamped `entry_ts_ms` applies:
/// the earlier of the newest applied entry's timestamp and the
/// entry's own, never a node's clock. So every replica expires the same records, and
/// one entry stamped by a skewed leader can't expire everything written after it.
/// `None` for an entry with no timestamp of its own.
#[must_use]
pub fn expiry_now(newest_ts_ms: u64, entry_ts_ms: Option<u64>) -> Option<u64> {
    entry_ts_ms.map(|ts| ts.min(newest_ts_ms))
}

/// Store `record` under `key` (the stored key, `caller|key`) and append the key
/// to the ring of `class` ([`class_of`] the call's key).
pub fn record(
    tx: &mut StateTx<'_>,
    rows: &Rows,
    rings: &mut [Ring; 2],
    class: usize,
    key: &str,
    record: &[u8],
) {
    tx.put_hidden(rows.tag, key.as_bytes(), record);
    let ring = &mut rings[class];
    tx.put((rows.ring)(class as u8, ring.next), key.as_bytes().to_vec());
    ring.next += 1;
}

/// Forget what retention lets go: in each class, oldest first, every record whose expiry
/// is at or before `now_ms` (see [`expiry_now`]; `None` for an entry with no
/// timestamp of its own, which expires nothing by time),
/// but never one of the class's newest `limits.keep`; then, while the app holds
/// more than `limits.cap`, the oldest `node:` record while that class is above its
/// floor, and only then the oldest caller record above its floor: a burst of keyless
/// calls never evicts a caller's own record, and the cap never takes a class below
/// its floor. Together they drop
/// at most `limits.step` records ([`EXPIRY_STEP`]); what's left waits for the next
/// entries. `stamps` reads a
/// stored record's `(expires_ms, index of the entry that wrote it)`.
pub fn expire(
    tx: &mut StateTx<'_>,
    rows: &Rows,
    rings: &mut [Ring; 2],
    limits: Limits,
    now_ms: Option<u64>,
    stamps: impl Fn(&[u8]) -> Option<(u64, u64)>,
) {
    // Records this entry may still drop (`limits.step`); the rest waits for the next.
    let mut budget = limits.step;
    for (c, ring) in rings.iter_mut().enumerate() {
        let Some(now_ms) = now_ms else {
            break;
        };
        while ring.first < ring.next && budget > 0 {
            if ring.len() <= limits.keep[c] {
                break;
            }
            let slot = (rows.ring)(c as u8, ring.first);
            let Some(key) = tx.get(&slot) else {
                if tx.failed() {
                    return;
                }
                ring.first += 1;
                continue;
            };
            let live = match tx.get_hidden(rows.tag, &key) {
                None => false,
                Some(r) => match stamps(&r) {
                    Some((expires_ms, _)) => expires_ms > now_ms,
                    None => {
                        // Dropping a record this replica cannot read would forget
                        // what the others still answer from: stop instead.
                        tx.fail("an idempotency record does not decode");
                        return;
                    }
                },
            };
            if tx.failed() {
                return;
            }
            if live {
                break;
            }
            tx.delete_hidden(rows.tag, &key);
            tx.delete(slot);
            ring.first += 1;
            budget -= 1;
        }
    }
    while rings[0].len() + rings[1].len() > limits.cap && budget > 0 {
        // The front of each ring above its floor; a ring at or below its floor is
        // never evicted from.
        let front = |c: usize, ring: Ring| -> Option<(Vec<u8>, Option<Vec<u8>>)> {
            (ring.len() > limits.keep[c]).then(|| {
                let slot = (rows.ring)(c as u8, ring.first);
                let key = tx.get(&slot);
                (slot, key)
            })
        };
        // `node:` records go first: a burst of keyless calls never evicts a caller's
        // own record while the `node:` class is above its floor.
        let fronts = [front(0, rings[0]), front(1, rings[1])];
        if tx.failed() {
            return;
        }
        let c = match (&fronts[0], &fronts[1]) {
            (_, Some(_)) => 1,
            (Some(_), None) => 0,
            (None, None) => break,
        };
        let Some((slot, key)) = fronts[c].clone() else {
            break;
        };
        if let Some(key) = key {
            tx.delete_hidden(rows.tag, &key);
        }
        tx.delete(slot);
        rings[c].first += 1;
        budget -= 1;
    }
}

#[cfg(test)]
mod tests;
