//! The two caps on what one run writes, shared by every call that adds to its log entry:
//! [`MAX_WRITES`] storage writes and [`MAX_RUN_BYTES`] bytes of keys, values, events,
//! xcalls and started actions. Past either, the call is a soft [`RunLimit`], decided only
//! by what the run wrote before it, so every node answers the same.

use std::fmt;

use super::HostCore;
use crate::types::HostDenied;

/// Bytes one run may write: the keys and values of every `put` and `add`, the key of every
/// `delete` (each overwrite counts again: the overlay keeps every version) plus the name,
/// data and audience strings of every event. The host call that would pass it is refused
/// with a soft [`RunLimit`] before the bytes are kept, so the overlay and the events of a
/// run never hold more than this. Equal to the executor's log-entry cap
/// (`calimero_log::MAX_ENTRY_BYTES`, 1 MiB), which still checks the encoded entry.
pub const MAX_RUN_BYTES: usize = 1024 * 1024;
/// The refusal of a write past [`MAX_RUN_BYTES`]: the executor's refusal of an entry over
/// its cap, made early.
pub const ENTRY_TOO_LARGE: &str = "entry too large";
/// Writes per run: `put`, `delete` and `add` count one each; the next one is refused.
pub const MAX_WRITES: u32 = 10_000;
/// The trap detail of a write past [`MAX_WRITES`] through the trapping `storage.put`,
/// `delete` and `add` (components built before WIT 0.5.7).
pub const TOO_MANY_WRITES: &str = "more than 10,000 writes in one run";

/// Which of a run's write limits a refused write passed (WIT `run-limit`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunLimitKind {
    /// [`MAX_WRITES`].
    Writes,
    /// [`MAX_RUN_BYTES`].
    Bytes,
}

/// A write, event, xcall or started action past one of the run's limits, answered to the
/// guest as a soft error (WIT `limit-exceeded`, 0.5.7) rather than a trap. Nothing of the
/// refused call is kept or counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunLimit {
    pub limit: RunLimitKind,
    /// The limit: [`MAX_WRITES`] or [`MAX_RUN_BYTES`].
    pub max: u64,
    /// What the run would have reached with the refused call: the write's number, or the
    /// run's bytes with it.
    pub attempted: u64,
}

impl RunLimit {
    /// The trap a component built before WIT 0.5.7 gets through `storage.put`, `delete` or
    /// `add`: the details it always got.
    #[must_use]
    pub fn denied(self) -> HostDenied {
        HostDenied::new(match self.limit {
            RunLimitKind::Writes => TOO_MANY_WRITES,
            RunLimitKind::Bytes => ENTRY_TOO_LARGE,
        })
    }
}

impl fmt::Display for RunLimit {
    /// The soft error string of `emit`, `xcall.send` and `start-action`: [`ENTRY_TOO_LARGE`]
    /// (or [`TOO_MANY_WRITES`]) with the run's total and the limit.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            limit,
            max,
            attempted,
        } = *self;
        match limit {
            RunLimitKind::Writes => {
                write!(f, "{TOO_MANY_WRITES}: write {attempted} of at most {max}")
            }
            RunLimitKind::Bytes => write!(
                f,
                "{ENTRY_TOO_LARGE}: the run would write {attempted} bytes, over {max}"
            ),
        }
    }
}

impl HostCore {
    /// Whether the run is under [`MAX_WRITES`]: the soft refusal of `put`, `delete` and
    /// `add`. The caller counts the write once it is made.
    pub(super) fn count_write(&self) -> Result<(), RunLimit> {
        if self.writes >= MAX_WRITES {
            return Err(RunLimit {
                limit: RunLimitKind::Writes,
                max: u64::from(MAX_WRITES),
                attempted: u64::from(self.writes) + 1,
            });
        }
        Ok(())
    }

    /// Counts `bytes` against [`MAX_RUN_BYTES`] before they are kept; past it the call is
    /// refused with the run's total and nothing is counted.
    pub(super) fn charge(&mut self, bytes: usize) -> Result<(), RunLimit> {
        self.run_bytes = self.total_with(bytes)?;
        Ok(())
    }

    /// The run's bytes with `bytes` more, not counted yet; refused as [`Self::charge`] is.
    pub(super) fn total_with(&self, bytes: usize) -> Result<usize, RunLimit> {
        let total = self.run_bytes.saturating_add(bytes);
        if total > MAX_RUN_BYTES {
            return Err(RunLimit {
                limit: RunLimitKind::Bytes,
                max: MAX_RUN_BYTES as u64,
                attempted: total as u64,
            });
        }
        Ok(total)
    }
}
