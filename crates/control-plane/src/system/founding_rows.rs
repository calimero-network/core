//! The rows of an organization's group that its backup holds: those a cluster founded again reads
//! of it, as root's mirror has the rest ([`super::tenant_sync::root_view`]).
//!
//! Spec: [Founding again](https://calimero-network.github.io/core/protocol/storage/#founding-again)

use calimero_collections::encoding::key::KeyPart;

use super::rows::{self, RowPairs, RowWrites};
use super::shard::Family;
use super::{SystemMachine, UsedProofRows};

/// The encoded prefixes of `org`'s own record, its invites, the proofs it used and its operator
/// time.
fn prefixes(org: &str) -> [Vec<u8>; 4] {
    let mut record = vec![KeyPart::Str("orgs".into()), KeyPart::Str("m".into())];
    record.extend(rows::owned(Family::Orgs, org));
    let table = |name: &str| rows::encoded(&[KeyPart::Str(name.into())]);
    [
        rows::encoded(&record),
        table("invites"),
        table(<UsedProofRows as rows::Collection>::NAME),
        rows::Tracked::<u64>::key("operator_time"),
    ]
}

/// Which rows count, and when they last changed. Local to this process: `apply` reads nothing of it.
#[derive(Debug, Default)]
pub(super) struct FoundingRows {
    /// Empty where no organization's group is kept.
    prefixes: Vec<Vec<u8>>,
    /// The last entry that wrote one; `None`: not known since the state was read back.
    changed: Option<u64>,
}

impl FoundingRows {
    pub(super) fn of(org: Option<&str>) -> Self {
        Self {
            prefixes: org.map(|o| prefixes(o).to_vec()).unwrap_or_default(),
            changed: None,
        }
    }

    /// Entry `index` wrote what `flush` hands to its writer.
    pub(super) fn note(
        &mut self,
        index: u64,
        tx: &mut dyn RowWrites,
        flush: impl FnOnce(&mut dyn RowWrites),
    ) {
        let mut seen = Seen {
            tx,
            prefixes: &self.prefixes,
            one: false,
        };
        flush(&mut seen);
        if seen.one || self.changed.is_none() {
            self.changed = Some(index);
        }
    }
}

/// A batch that notes whether a row under one of `prefixes` went into it.
struct Seen<'t> {
    tx: &'t mut dyn RowWrites,
    prefixes: &'t [Vec<u8>],
    one: bool,
}

impl Seen<'_> {
    fn look(&mut self, key: &[u8]) {
        self.one = self.one || self.prefixes.iter().any(|p| key.starts_with(p));
    }
}

impl RowWrites for Seen<'_> {
    fn put(&mut self, key: Vec<u8>, value: Vec<u8>) {
        self.look(&key);
        self.tx.put(key, value);
    }

    fn delete(&mut self, key: Vec<u8>) {
        self.look(&key);
        self.tx.delete(key);
    }

    fn put_hidden(&mut self, tag: u8, key: &[u8], value: &[u8]) {
        self.tx.put_hidden(tag, key, value);
    }

    fn delete_hidden(&mut self, tag: u8, key: &[u8]) {
        self.tx.delete_hidden(tag, key);
    }

    fn fail(&mut self, why: &dyn std::fmt::Display) {
        self.tx.fail(why);
    }
}

impl SystemMachine {
    /// Whether an entry after `index` may have changed a row of [`Self::founding_rows`].
    #[must_use]
    pub fn founding_rows_changed_since(&self, index: u64) -> bool {
        self.founding.changed.is_none_or(|at| at > index)
    }

    /// The rows an organization's backup holds, in key order.
    ///
    /// # Errors
    /// A row that does not read.
    pub fn founding_rows(&self) -> eyre::Result<RowPairs> {
        let Some(store) = self.state.store() else {
            eyre::bail!("the state is not in a group's store");
        };
        // A fault another read met is not this one's.
        let _before = store.take_fault();
        let under = self.founding.prefixes.iter();
        let mut found: RowPairs = under.flat_map(|p| store.rows_under(p)).collect();
        if let Some(fault) = store.take_fault() {
            eyre::bail!("the organization's rows do not read: {fault}");
        }
        found.sort();
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::rows::{MemGroup, Store};
    use crate::system::shard::ShardId;

    #[test]
    fn a_fault_an_earlier_read_met_does_not_fail_the_backup() {
        let role = ShardId::Tenant("acme".into());
        let mut machine = SystemMachine::new("c".into(), role);
        let store = Store::new(std::sync::Arc::new(MemGroup::new(1)));
        machine.state.attach(store.clone());
        store.fault("met by another read");
        assert!(machine.founding_rows().unwrap().is_empty());
    }
}
