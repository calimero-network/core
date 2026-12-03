//! The system group on this node: the control plane's state and rules
//! ([`calimero_control_plane::system`], re-exported here whole) run as a `calimero-log`
//! [`Machine`], with its store on the group's rows ([`LogRows`], [`LogTx`]) and what each
//! applied entry may change sent to live views ([`EffectsTx`]).
//!
//! Spec: [System group](https://calimero-network.github.io/core/protocol/system-group/).

use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use calimero_log::{GroupState, Machine, StateTx};
use tokio::sync::broadcast;

pub use calimero_control_plane::system::*;

use self::effects::SysEffect;

/// Effects one node's system machine buffers for slow watch streams; one that falls behind
/// treats what it missed as [`SysEffect::All`].
pub const SYS_EFFECTS_BUFFER: usize = 1_024;

/// Where a system machine sends the effect of each entry it applied, while anyone listens.
#[derive(Clone)]
pub struct EffectsTx(broadcast::Sender<Arc<(u64, SysEffect)>>);

impl Default for EffectsTx {
    fn default() -> Self {
        Self(broadcast::channel(SYS_EFFECTS_BUFFER).0)
    }
}

impl EffectsTx {
    /// Sends `effect` of entry `index` (nothing when nobody listens).
    pub fn send(&self, index: u64, effect: SysEffect) {
        if self.0.receiver_count() > 0 {
            let _receivers = self.0.send(Arc::new((index, effect)));
        }
    }

    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<(u64, SysEffect)>> {
        self.0.subscribe()
    }
}

/// The system group's state machine as the log runs it: the control plane's
/// ([`calimero_control_plane::system::SystemMachine`], reached through `Deref`), and where
/// its applied entries' effects go.
#[derive(Default)]
pub struct SystemMachine {
    machine: calimero_control_plane::system::SystemMachine,
    /// What each applied entry may change for live views ([`effects`]), while anyone watches.
    pub effects: EffectsTx,
}

impl SystemMachine {
    /// The system machine of the cluster named `cluster`, serving `role`.
    #[must_use]
    pub fn new(cluster: String, role: shard::ShardId) -> Self {
        Self {
            machine: calimero_control_plane::system::SystemMachine::new(cluster, role),
            effects: EffectsTx::default(),
        }
    }

    /// The root group's machine of the cluster named `cluster`.
    #[must_use]
    pub fn root(cluster: String) -> Self {
        Self::new(cluster, shard::ShardId::Root)
    }
}

impl Deref for SystemMachine {
    type Target = calimero_control_plane::system::SystemMachine;

    fn deref(&self) -> &Self::Target {
        &self.machine
    }
}

impl DerefMut for SystemMachine {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.machine
    }
}

impl Machine for SystemMachine {
    fn attach(&mut self, state: GroupState) {
        self.machine.attach_store(store_over(state));
    }

    fn apply(&mut self, index: u64, command: &[u8], state: &mut StateTx<'_>) -> Vec<u8> {
        let (out, effect) = self
            .machine
            .apply_entry(index, command, &mut LogTx(state), || {
                crate::metrics::undecodable_entry(crate::metrics::LogKind::System)
            });
        if let Some(effect) = effect {
            self.effects.send(index, effect);
        }
        out
    }

    fn committed(&mut self) {
        self.machine.committed();
    }

    /// Read the state again from the group's rows (after a restart, a snapshot install, or
    /// the group's Raft core stopping); a machine with no store (a unit test's) holds its rows
    /// itself, and keeps them. `_data` is empty: a disk machine has no checkpoint.
    fn restore(&mut self, _data: &[u8]) -> eyre::Result<()> {
        self.machine.reopen()?;
        self.effects.send(self.machine.index(), SysEffect::All);
        Ok(())
    }
}

/// A group's committed rows as the control plane's store reads them ([`rows::GroupRows`]).
#[derive(Clone)]
pub struct LogRows(pub GroupState);

impl rows::GroupRows for LogRows {
    fn group(&self) -> u64 {
        self.0.group()
    }

    fn try_get(&self, key: &[u8]) -> eyre::Result<Option<Vec<u8>>> {
        self.0.try_get(key)
    }

    fn try_get_hidden(&self, tag: u8, key: &[u8]) -> eyre::Result<Option<Vec<u8>>> {
        self.0.try_get_hidden(tag, key)
    }

    fn scan(
        &self,
        from: &[u8],
        f: &mut dyn FnMut(&[u8], &[u8]) -> eyre::Result<bool>,
    ) -> eyre::Result<()> {
        self.0.scan(from, f)
    }

    fn scan_hidden(
        &self,
        tag: u8,
        f: &mut dyn FnMut(&[u8], &[u8]) -> eyre::Result<bool>,
    ) -> eyre::Result<()> {
        self.0.scan_hidden(tag, f)
    }
}

/// An entry's batch as the control plane's store writes to it ([`rows::RowWrites`]).
pub struct LogTx<'t, 's>(pub &'t mut StateTx<'s>);

impl rows::RowWrites for LogTx<'_, '_> {
    fn put(&mut self, key: Vec<u8>, value: Vec<u8>) {
        self.0.put(key, value);
    }

    fn delete(&mut self, key: Vec<u8>) {
        self.0.delete(key);
    }

    fn put_hidden(&mut self, tag: u8, key: &[u8], value: &[u8]) {
        self.0.put_hidden(tag, key, value);
    }

    fn delete_hidden(&mut self, tag: u8, key: &[u8]) {
        self.0.delete_hidden(tag, key);
    }

    fn fail(&mut self, why: &dyn std::fmt::Display) {
        self.0.fail(why);
    }
}

/// The control plane's store over `state`'s rows.
#[must_use]
pub fn store_over(state: GroupState) -> rows::Store {
    rows::Store::new(Arc::new(LogRows(state)))
}
