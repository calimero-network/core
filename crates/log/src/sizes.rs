//! How many bytes a group's state and its log take on this node, kept as they change.
//!
//! Each is a row in `meta`, written in the batch that changes the rows it counts, so a crash
//! keeps both or neither. The rows are this node's own: they are in no snapshot, digest or
//! message. A store whose rows were written without them is counted once, in the background,
//! while the group already runs ([`count_state`], [`crate::store::LogStore::count`]).
//!
//! Spec: [Storage](https://calimero-network.github.io/core/protocol/storage/)

use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};

use crate::machine::Shared;
use crate::store::{Column, Db, GroupState, Transaction};
use crate::types::GroupId;

/// The group meta row its state's size lives in ([`StateBytesAt`]).
pub(crate) const STATE_BYTES_META: &str = "state-bytes";
/// The group meta row its log's size lives in (a `u64`).
pub(crate) const LOG_BYTES_META: &str = "log-bytes";
/// What a state row's key takes before the machine's key: the group and its generation.
const STATE_PREFIX_BYTES: usize = 12;

/// A state's size and the applied index it was counted at: a row at another index was left
/// behind by a release that does not keep it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StateBytesAt {
    pub index: u64,
    pub bytes: u64,
}

/// A size kept by adding what each write changes. While it is not `known` the rows were
/// never counted, and `bytes` is only what changed since the group opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    bytes: i64,
    known: bool,
}

impl Tally {
    pub(crate) fn of(bytes: u64) -> Self {
        Self {
            bytes: signed(bytes),
            known: true,
        }
    }

    pub(crate) fn plus(self, change: i64) -> Self {
        Self {
            bytes: self.bytes.saturating_add(change),
            ..self
        }
    }

    /// `None` until the rows are counted.
    pub(crate) fn known(self) -> Option<u64> {
        self.known.then(|| u64::try_from(self.bytes).unwrap_or(0))
    }

    /// No longer known, but still followed: a count under way stays right.
    pub(crate) fn forget(self) -> Self {
        Self {
            known: false,
            ..self
        }
    }

    /// The size now, from the `counted` bytes of a view pinned when the tally was `then`.
    pub(crate) fn settled(self, counted: u64, then: Self) -> Self {
        Self::of(0)
            .plus(signed(counted))
            .plus(self.bytes.saturating_sub(then.bytes))
    }
}

fn signed(bytes: u64) -> i64 {
    i64::try_from(bytes).unwrap_or(i64::MAX)
}

/// What a state row takes as stored.
pub(crate) fn row_bytes(key: &[u8], value: &[u8]) -> u64 {
    (STATE_PREFIX_BYTES + key.len() + value.len()) as u64
}

/// How a state's size moves when row `key` goes from `old` to `new` (`None`: absent).
pub(crate) fn row_change(key: &[u8], old: Option<&[u8]>, new: Option<&[u8]>) -> i64 {
    let size = |v: Option<&[u8]>| v.map_or(0, |v| signed(row_bytes(key, v)));
    size(new) - size(old)
}

/// Stage a state's size at `index`, if it is known.
pub(crate) fn stage_state_bytes(
    db: &Db,
    tx: &mut Transaction,
    group: GroupId,
    index: u64,
    size: Tally,
) -> eyre::Result<()> {
    let Some(bytes) = size.known() else {
        return Ok(());
    };
    db.stage_meta(tx, group, STATE_BYTES_META, &StateBytesAt { index, bytes })
}

/// Count a state that opened without its size, while entries go on applying: the rows of a
/// pinned view, then what changed since. `stop` ends it early, with nothing written.
pub(crate) fn count_state<M>(
    state: &GroupState,
    shared: &Shared<M>,
    stop: &dyn Fn() -> bool,
) -> eyre::Result<()> {
    let st = shared.read().map_err(|e| eyre::eyre!("{e}"))?;
    if st.size.known().is_some() {
        return Ok(());
    }
    let then = st.size;
    let prefix = crate::store::state_prefix(state.group, state.generation.load(Ordering::Acquire));
    let mut guard = Some(st);
    let mut counted = 0_u64;
    state.db.scan_pinned(Column::State, &prefix, |k, v| {
        // The view is pinned: let applies continue.
        drop(guard.take());
        if stop() || !k.starts_with(&prefix) {
            return Ok(false);
        }
        counted += (k.len() + v.len()) as u64;
        Ok(true)
    })?;
    drop(guard);
    let mut st = shared.write().map_err(|e| eyre::eyre!("{e}"))?;
    // Known by now: an install or a replace wrote the state anew, with its size.
    if stop() || st.size.known().is_some() {
        return Ok(());
    }
    let size = st.size.settled(counted, then);
    let mut tx = Transaction::default();
    stage_state_bytes(&state.db, &mut tx, state.group, st.applied_index(), size)?;
    state.db.commit(&tx, false)?;
    st.size = size;
    tracing::info!(
        group = state.group,
        bytes = size.known(),
        "the state's size was counted from its rows"
    );
    Ok(())
}

#[cfg(test)]
#[cfg(feature = "testing")]
mod tests;
