//! Which accounts root's entries changed, in the order they applied: what
//! `Node::sync_tenant` reads to bring a tenant's copies of its members' accounts to root's,
//! in place of every member's account.
//!
//! Local to the machine, never logged or snapshotted (apply reads nothing from it), as the
//! registries epoch is: a machine made again (a restart, a snapshot install) starts a new
//! log under a new epoch, and a mark taken from another one reads as unknown, so the caller
//! diffs every member once more. It keeps the latest change of at most [`KEPT`] accounts;
//! a mark older than the oldest it lost reads as unknown too.
//!
//! Design: [Areas own their tables](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-code.md#3-areas-own-their-tables).

use std::collections::{BTreeMap, BTreeSet};

use crate::types::AccountId;

/// How many accounts' latest changes the log keeps.
pub const KEPT: usize = 100_000;

/// A point in a machine's account log: the log's epoch and the last change it held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccountMark {
    epoch: u64,
    seq: u64,
}

/// The accounts root's entries changed (see the module).
#[derive(Debug)]
pub struct AccountLog {
    epoch: u64,
    seq: u64,
    /// The latest change this log lost (dropped past [`KEPT`]): a mark before it reads as
    /// unknown.
    floor: u64,
    by_seq: BTreeMap<u64, AccountId>,
    seq_of: BTreeMap<AccountId, u64>,
}

impl Default for AccountLog {
    fn default() -> Self {
        Self {
            epoch: super::next_registries_epoch(),
            seq: 0,
            floor: 0,
            by_seq: BTreeMap::new(),
            seq_of: BTreeMap::new(),
        }
    }
}

impl AccountLog {
    /// Note `accounts` changed by the entry just applied.
    pub fn note(&mut self, accounts: Vec<AccountId>) {
        for id in accounts {
            self.seq += 1;
            if let Some(old) = self.seq_of.insert(id.clone(), self.seq) {
                let _gone = self.by_seq.remove(&old);
            }
            let _prev = self.by_seq.insert(self.seq, id);
        }
        while self.by_seq.len() > KEPT {
            if let Some((seq, id)) = self.by_seq.pop_first() {
                let _gone = self.seq_of.remove(&id);
                self.floor = seq;
            }
        }
    }

    /// Where the log stands now.
    #[must_use]
    pub const fn mark(&self) -> AccountMark {
        AccountMark {
            epoch: self.epoch,
            seq: self.seq,
        }
    }

    /// The accounts changed after `mark`; `None` when this log cannot tell (another
    /// machine's mark, or one older than what it kept).
    #[must_use]
    pub fn since(&self, mark: AccountMark) -> Option<BTreeSet<AccountId>> {
        if mark.epoch != self.epoch || mark.seq < self.floor {
            return None;
        }
        Some(
            self.by_seq
                .range(mark.seq + 1..)
                .map(|(_, id)| id.clone())
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mark reads back the accounts changed after it, each once, and nothing it saw.
    #[test]
    fn a_mark_reads_the_accounts_changed_after_it() {
        let mut log = AccountLog::default();
        log.note(vec!["a".into(), "b".into()]);
        let mark = log.mark();
        assert_eq!(log.since(mark), Some(BTreeSet::new()));
        log.note(vec!["b".into()]);
        log.note(vec!["c".into(), "b".into()]);
        assert_eq!(
            log.since(mark),
            Some(["b".to_owned(), "c".to_owned()].into())
        );
    }

    /// Another log's mark, and one older than what the log kept, read as unknown.
    #[test]
    fn a_mark_the_log_cannot_answer_reads_as_unknown() {
        let mut log = AccountLog::default();
        let other = AccountLog::default();
        assert_eq!(log.since(other.mark()), None, "another machine's");
        let old = log.mark();
        log.note((0..=KEPT).map(|i| format!("a{i}")).collect());
        assert_eq!(log.since(old), None, "older than the log keeps");
        let recent = log.mark();
        log.note(vec!["z".into()]);
        assert_eq!(log.since(recent), Some(["z".to_owned()].into()));
    }
}
