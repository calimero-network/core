//! How many bytes a group's state and its log take on this node, kept as they change.
//!
//! Each is a row in `meta`, written in the batch that changes the rows it counts, so a crash
//! keeps both or neither. The rows are this node's own: they are in no snapshot, digest or
//! message. A size whose rows changed without it (an earlier release's), or that proved wrong,
//! is counted again in the background while the group runs ([`count_state`],
//! [`crate::store::LogStore::count`]).
//!
//! Spec: [Storage](https://calimero-network.github.io/core/protocol/storage/)

use std::sync::atomic::Ordering;
use std::time::Instant;

use openraft::impls::leader_id_adv::LeaderId as CommittedLeaderId;
use serde::{Deserialize, Serialize};

use crate::machine::Shared;
use crate::store::{Column, Db, GroupState, Transaction};
use crate::types::{GroupId, LogId, NodeId};

/// The group meta row its state's size lives in ([`StateBytesAt`]).
pub(crate) const STATE_BYTES_META: &str = "state-bytes";
/// The group meta row its log's size lives in ([`LogBytesAt`]).
pub(crate) const LOG_BYTES_META: &str = "log-bytes";
/// What a state row's key takes before the machine's key: the group and its generation.
const STATE_PREFIX_BYTES: usize = 12;

/// A state's size and the applied index it was counted at: a row at another index was left
/// behind by a release that does not keep it. Stored without field names, as [`LogBytesAt`] is:
/// every batch writes both to the write-ahead log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "(u64, u64)", into = "(u64, u64)")]
pub(crate) struct StateBytesAt {
    pub index: u64,
    pub bytes: u64,
}

impl From<(u64, u64)> for StateBytesAt {
    fn from((index, bytes): (u64, u64)) -> Self {
        Self { index, bytes }
    }
}

impl From<StateBytesAt> for (u64, u64) {
    fn from(at: StateBytesAt) -> Self {
        (at.index, at.bytes)
    }
}

/// A log's size and the ends of the log it was counted over: with others, a release that does
/// not keep it wrote or purged entries since. Ids, not indexes, so entries replaced by a later
/// leader's up to the same index show too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "StoredLogBytes", into = "StoredLogBytes")]
pub(crate) struct LogBytesAt {
    pub last: Option<LogId>,
    pub purged: Option<LogId>,
    pub bytes: u64,
}

/// A log id's term, node and index.
type StoredId = (u64, NodeId, u64);
type StoredLogBytes = (Option<StoredId>, Option<StoredId>, u64);

impl From<StoredLogBytes> for LogBytesAt {
    fn from((last, purged, bytes): StoredLogBytes) -> Self {
        let id = |(term, node_id, index)| LogId::new(CommittedLeaderId { term, node_id }, index);
        Self {
            last: last.map(id),
            purged: purged.map(id),
            bytes,
        }
    }
}

impl From<LogBytesAt> for StoredLogBytes {
    fn from(at: LogBytesAt) -> Self {
        let parts = |l: LogId| {
            let leader = l.committed_leader_id();
            (leader.term, leader.node_id, l.index)
        };
        (at.last.map(parts), at.purged.map(parts), at.bytes)
    }
}

/// A size kept by adding what each write changes. While it is not `known`, `bytes` is only
/// followed, from a start nobody counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    bytes: i64,
    known: bool,
    /// Moved each time `bytes` is set anew, not added to: a count begun before says nothing
    /// about it.
    line: u32,
}

impl Tally {
    pub(crate) fn of(bytes: u64) -> Self {
        Self::default().reset(bytes)
    }

    /// Set to `bytes`, counted from every row.
    pub(crate) fn reset(self, bytes: u64) -> Self {
        Self {
            bytes: signed(bytes),
            known: true,
            line: self.line.wrapping_add(1),
        }
    }

    pub(crate) fn plus(self, change: i64) -> Self {
        Self {
            bytes: self.bytes.saturating_add(change),
            ..self
        }
    }

    /// `None` until the rows are counted, and for a size that cannot be right.
    pub(crate) fn known(self) -> Option<u64> {
        u64::try_from(self.bytes).ok().filter(|_| self.known)
    }

    /// No longer known, but still followed: a count under way stays right.
    pub(crate) fn forget(self) -> Self {
        Self {
            known: false,
            ..self
        }
    }

    /// Without the `gone` bytes of rows deleted, or [`Self::lost`] when nobody read them all.
    pub(crate) fn less(self, gone: Option<u64>, state: &GroupState) -> Self {
        gone.map_or_else(|| self.lost(state), |gone| self.plus(-signed(gone)))
    }

    /// Not known, nor followed any more: a count under way is void, and a new one is asked for.
    pub(crate) fn lost(self, state: &GroupState) -> Self {
        state.flags.recount.notify_one();
        self.reset(0).forget()
    }

    /// A known size below zero is wrong: given up, with a log line and a call for a recount.
    pub(crate) fn checked(self, what: &str, state: &GroupState) -> Self {
        if !self.known || self.bytes >= 0 {
            return self;
        }
        tracing::warn!(
            group = state.group,
            what,
            bytes = self.bytes,
            "a kept size fell below zero: it is counted again"
        );
        state.flags.recount.notify_one();
        self.forget()
    }

    /// The size now, from the `counted` bytes of a view pinned when the tally was `then`;
    /// `None` when it was set anew since.
    pub(crate) fn settled(self, counted: u64, then: Self) -> Option<Self> {
        let since = self.bytes.saturating_sub(then.bytes);
        (self.line == then.line).then(|| self.reset(counted).plus(since))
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

/// Stage a state's size at `index`; one that is not known leaves no row.
pub(crate) fn stage_state_bytes(
    db: &Db,
    tx: &mut Transaction,
    group: GroupId,
    index: u64,
    size: Tally,
) -> eyre::Result<()> {
    let Some(bytes) = size.known() else {
        db.stage_drop_meta(tx, group, STATE_BYTES_META);
        return Ok(());
    };
    db.stage_meta(tx, group, STATE_BYTES_META, &StateBytesAt { index, bytes })
}

/// Count a state whose size is not known, while entries go on applying: the rows of a pinned
/// view, then what changed since. `stop` ends it early, with nothing written.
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
    let began = Instant::now();
    tracing::info!(group = state.group, "counting the state's size");
    let rested = state.db.scan_resting(Column::State, &prefix, |k, v| {
        // The view is pinned: let applies continue.
        drop(guard.take());
        #[cfg(feature = "testing")]
        state
            .db
            .pause_build(state.group, crate::testing::BuildPoint::Count);
        if stop() || !k.starts_with(&prefix) {
            return Ok(false);
        }
        counted += (k.len() + v.len()) as u64;
        Ok(true)
    })?;
    drop(guard);
    settle_state(state, shared, counted, then, stop)?;
    if !stop() {
        tracing::info!(
            group = state.group,
            bytes = counted,
            seconds = began.elapsed().as_secs_f32(),
            resting_seconds = rested.as_secs_f32(),
            "the state's rows were counted"
        );
    }
    Ok(())
}

/// Set a state's size from the `counted` bytes of a view pinned when it was `then`, unless
/// `stop` says to leave it, or the state was replaced or counted anew since.
pub(crate) fn settle_state<M>(
    state: &GroupState,
    shared: &Shared<M>,
    counted: u64,
    then: Tally,
    stop: &dyn Fn() -> bool,
) -> eyre::Result<()> {
    #[cfg(feature = "testing")]
    state
        .db
        .pause_build(state.group, crate::testing::BuildPoint::Settle);
    let mut st = shared.write().map_err(|e| eyre::eyre!("{e}"))?;
    if stop() || state.flags.removed.load(Ordering::Acquire) {
        return Ok(());
    }
    let Some(size) = st.size.settled(counted, then) else {
        return Ok(());
    };
    let mut tx = Transaction::default();
    stage_state_bytes(&state.db, &mut tx, state.group, st.applied_index(), size)?;
    state.db.commit(&tx, false)?;
    let (group, bytes, kept) = (state.group, size.known(), st.size.known());
    if kept.is_some() {
        tracing::warn!(
            group,
            bytes,
            kept,
            "the state's kept size was wrong: corrected"
        );
    } else {
        tracing::info!(group, bytes, "the state's size is known");
    }
    st.size = size;
    Ok(())
}

#[cfg(test)]
#[cfg(feature = "testing")]
mod tests;
