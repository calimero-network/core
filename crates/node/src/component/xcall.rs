//! A component app's xcalls: the outbox a run fills, the order and deduplication of
//! delivery, and the dead letters
//! ([Cross-app calls](https://calimero-network.github.io/core/protocol/xcall/)).
//!
//! - **Outbox**: an `Ok` entry's xcalls (`Outcome::xcalls`) are appended, in order, to the
//!   source app's outbox: the app table `outbox` by `seq` (`super::tables::Outbox`), `ComponentHead::outbox`
//!   naming the first and next sequence numbers. A failed run sends nothing.
//! - **Delivery**: the source's leader delivers the outbox in order, one message per target
//!   at a time, so messages reach each target in the order they were sent, and one target
//!   that waits does not hold the others (`Node::deliver_xcalls`; before
//!   `Feature::XcallTargetQueues` the head holds every message after it). The target runs
//!   the method as `kind = xcall-deliver` with `Caller::App(source)`; its ABI must allow the
//!   source (`allowApps`). Only within one organization, or one way from the target's
//!   deployment's hub to an `allowHub` method (`crossing`,
//!   [Deployment hubs](https://calimero-network.github.io/core/protocol/xcall/#deployment-hubs)).
//! - **Deduplication**: the target keeps, per source app, the highest sequence number
//!   it applied (`ComponentHead::watermarks`); a message at or below it is answered as
//!   delivered without running, so a leader change on either side never runs one twice.
//! - **Retry and dead letters**: a timeout or an unreachable target is retried with
//!   backoff for up to [`XCALL_WINDOW_MS`] from the send; then, or at once for a deleted
//!   target, one outside the organization, or one that is not a component, the message
//!   goes to the source's dead letters (the table `deadLetters`, the newest [`MAX_DEAD_LETTERS`]) and
//!   the source's `onXcallFailed`, if its ABI has one that allows the system, runs.
//!   Anything the target answered, an app error or a trap included, is a final answer.
//! - **Chain budget**: a message carries how many deliveries it and every xcall it leads
//!   to may still take ([`share_budget`]); one sent with none left goes to the dead letters
//!   at once ([Chain budget](https://calimero-network.github.io/core/protocol/xcall/#chain-budget)).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::blobs::{sources_overflow, BlobRecord, BlobTable};
use super::parse_hex32;
use super::tables::AppTables;
use super::FileMark;
use calimero_log::StateTx;

/// Messages one app's outbox holds; an xcall past it goes to the dead letters at once.
pub const MAX_OUTBOX: u64 = 10_000;
/// Dead letters one app keeps (the oldest go first).
pub const MAX_DEAD_LETTERS: u64 = 1_000;
/// How long a message is retried, from its send (app time), before it is dead-lettered.
pub const XCALL_WINDOW_MS: u64 = 60 * 60 * 1_000;
/// Source apps one target keeps a watermark for; past it the lowest watermark is dropped
/// (its source's next message then runs even if it was delivered before).
pub const MAX_WATERMARKS: usize = 10_000;
/// The longest wait between two attempts at one message.
pub const MAX_BACKOFF_MS: u64 = 30_000;
/// Messages one round of the leader's poll delivers at most.
pub const DELIVER_BATCH: usize = 16;
/// Outbox rows one round of the leader's poll reads, from the head, looking for each target's
/// next message: a target whose message waits holds only its own.
pub const DELIVER_SCAN: u64 = 256;
/// Bytes of a dead letter's reason.
pub const MAX_REASON_BYTES: usize = 512;
/// Deliveries one message sent by a run no xcall delivered (a client's call, a tick, an
/// action, a follow-up) and every xcall it leads to may take together
/// ([Chain budget](https://calimero-network.github.io/core/protocol/xcall/#chain-budget)).
pub const MAX_XCALL_CHAIN: u32 = 128;
/// The dead letter of a message sent with no budget left.
pub const XCALL_CHAIN_SPENT: &str = "the xcall chain used its budget of deliveries";
/// Why a message naming a ref the app cannot send is dead-lettered.
pub const UNRESOLVED_REF: &str = "a ref the message names is not a file the app can send";
/// Why a message whose ref would name more origins than a file may is dead-lettered.
pub const TOO_MANY_ORIGINS: &str = "a file may come from only so many apps";
/// The refusal code of a call of a method the source's release lists to call as the person
/// when the person has not granted it.
pub const DELEGATION_REQUIRED: &str = "DELEGATION_REQUIRED";

/// An xcall as a run's outcome carries it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct XcallOut {
    pub app: String,
    pub method: String,
    pub args: Value,
    /// The person the sending run served, set by its leader: the delivery runs as them where they granted the
    /// source this method of the target (`Node::caller_for`); a method the source's release lists
    /// without that grant is refused, any other runs as the source app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<crate::types::Caller>,
    /// Whether the sending release lists this method of the target to call as the person, as
    /// its leader judged it when it logged the run. `None`: it could not say (the cluster
    /// version is below `Feature::DeclaredXcalls`, or the release's record kept no methods),
    /// and the delivery reads the release then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared: Option<bool>,
    /// Deliveries this message and every xcall it leads to may take ([`share_budget`]),
    /// set by the sending run's leader; `Some(0)` is dead-lettered at the send. `None`: no
    /// budget, and its delivery starts a chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<u32>,
    /// Byte refs of the source the target receives as its own (`xcall.send-with-bytes`), by id;
    /// apply records their marks from the source's records on the queued message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
}

/// A message waiting in the outbox.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Outgoing {
    pub seq: u64,
    pub app: String,
    pub method: String,
    pub args: Value,
    /// The entry timestamp it was sent at (app time).
    pub sent_ms: u64,
    /// [`XcallOut::on_behalf_of`]: a row an earlier release wrote has none, and is
    /// delivered as the source app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<crate::types::Caller>,
    /// [`XcallOut::declared`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared: Option<bool>,
    /// [`XcallOut::budget`]: a row an earlier release wrote has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<u32>,
    /// The ids of [`XcallOut::refs`]: the delivery reads each one's mark and origins from the
    /// source's record then, so a row stays small however large the files are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
}

/// A byte ref a delivery carries: the file's mark and the apps its bytes came from, which the
/// receiver records beside the sender.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutRef {
    pub mark: FileMark,
    pub sources: Vec<String>,
}

impl OutRef {
    /// The apps a delivery of the ref from `source` names: its own and the sender, sorted once.
    #[must_use]
    pub fn via(&self, source: &str) -> Vec<String> {
        (self.sources.iter().cloned())
            .chain([source.to_owned()])
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
}

/// A message that was never delivered.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeadLetter {
    /// Its outbox sequence number; for one sent with no budget left, which never takes
    /// one, the number the next message sent takes.
    pub seq: u64,
    /// The job whose delivered file this was; `seq` is then the delivery's index, not a message's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    pub app: String,
    pub method: String,
    pub reason: String,
    /// The entry timestamp it was dead-lettered at.
    pub at_ms: u64,
}

/// Which message a delivery is, carried by the target's entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct XcallFrom {
    pub source: String,
    pub seq: u64,
    /// [`Outgoing::budget`]: the deliveries this one and the xcalls its run sends may take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<u32>,
}

/// An app's outbox, dead letters and watermarks, kept in its `ComponentHead`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct XcallHead {
    /// The first sequence number still in the outbox, and the next one to assign.
    #[serde(default)]
    pub first: u64,
    #[serde(default)]
    pub next: u64,
    /// The dead letters kept: `[dead_first, dead_next)`.
    #[serde(default)]
    pub dead_first: u64,
    #[serde(default)]
    pub dead_next: u64,
    /// Per source app, the highest sequence number applied here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub watermarks: BTreeMap<String, u64>,
}

impl XcallHead {
    /// Messages waiting, counted from the head: a later message that already ended
    /// ([`Self::done`]) counts until the head moves past it.
    #[must_use]
    pub fn pending(&self) -> u64 {
        self.next - self.first
    }

    /// Append an `Ok` entry's xcalls sent by app `source` at `ts_ms`; one past [`MAX_OUTBOX`], or one with
    /// no budget left, is dead-lettered at once. With `keep_queue` (the entry's
    /// `Outcome::keep_queue`) one past a full outbox goes alone; without it, as an earlier
    /// release applied it, the outbox also skips every message queued before it.
    pub fn send(
        &mut self,
        tx: &mut StateTx<'_>,
        tables: &AppTables,
        xcalls: &[XcallOut],
        keep_queue: bool,
        (ts_ms, source): (u64, &str),
        blobs: &mut BlobTable,
    ) {
        for x in xcalls {
            if x.budget == Some(0) {
                // Never queued, so it takes no sequence number: the outbox keeps no gap.
                self.dead(
                    tables,
                    self.next,
                    &x.app,
                    &x.method,
                    XCALL_CHAIN_SPENT,
                    ts_ms,
                );
                continue;
            }
            if keep_queue && self.pending() >= MAX_OUTBOX {
                // Never queued, so it takes no sequence number, and the queue stays whole.
                self.dead(
                    tables,
                    self.next,
                    &x.app,
                    &x.method,
                    "the outbox is full",
                    ts_ms,
                );
                continue;
            }
            if let Some(why) = undeliverable(&x.refs, blobs, source) {
                // Never queued, so it takes no sequence number: the message goes whole or not.
                self.dead(tables, self.next, &x.app, &x.method, why, ts_ms);
                continue;
            }
            let seq = self.next;
            self.next += 1;
            if self.next - self.first > MAX_OUTBOX {
                // An earlier release's entry: it skips the queued messages as it did then.
                self.first = self.next;
                self.dead(tables, seq, &x.app, &x.method, "the outbox is full", ts_ms);
                continue;
            }
            for id in &x.refs {
                if let Some(raw) = parse_hex32(id) {
                    blobs.retain_idle(tx, &raw, ts_ms);
                }
            }
            let out = Outgoing {
                seq,
                app: x.app.clone(),
                method: x.method.clone(),
                args: x.args.clone(),
                sent_ms: ts_ms,
                on_behalf_of: x.on_behalf_of.clone(),
                declared: x.declared,
                budget: x.budget,
                refs: x.refs.clone(),
            };
            let _new = tables.outbox().insert(seq, out);
        }
    }

    /// Message `seq` of the outbox is done, delivered or (with a reason) dead-lettered:
    /// `message` is its row. The head ends whether or not its row is there; a later message
    /// ends only while its row is, which only a leader delivering each target on its own
    /// (`Feature::XcallTargetQueues`) proposes. The head then moves past every message that
    /// ended before it. Any other `seq` changes nothing (an older leader's answer).
    pub fn done(
        &mut self,
        tables: &AppTables,
        message: Option<Outgoing>,
        seq: u64,
        dead: Option<&str>,
        ts_ms: u64,
    ) -> bool {
        let head = seq == self.first;
        if seq < self.first || seq >= self.next || !head && message.is_none() {
            return false;
        }
        let _gone = tables.outbox().remove(&seq);
        if head {
            self.first += 1;
            while self.first < self.next && tables.outbox().get(&self.first).is_none() {
                self.first += 1;
            }
        }
        if let (Some(reason), Some(h)) = (dead, message) {
            self.dead(tables, seq, &h.app, &h.method, reason, ts_ms);
        }
        true
    }

    pub(super) fn dead(
        &mut self,
        tables: &AppTables,
        seq: u64,
        app: &str,
        method: &str,
        reason: &str,
        at_ms: u64,
    ) {
        let mut reason = reason.to_owned();
        if reason.len() > MAX_REASON_BYTES {
            let mut cut = MAX_REASON_BYTES;
            while !reason.is_char_boundary(cut) {
                cut -= 1;
            }
            reason.truncate(cut);
        }
        let letter = DeadLetter {
            seq,
            job: None,
            app: app.to_owned(),
            method: method.to_owned(),
            reason,
            at_ms,
        };
        self.push_dead(tables, letter);
    }

    /// Keeps `letter` among the newest [`MAX_DEAD_LETTERS`].
    pub(super) fn push_dead(&mut self, tables: &AppTables, letter: DeadLetter) {
        let _new = tables.dead_letters().insert(self.dead_next, letter);
        self.dead_next += 1;
        while self.dead_next - self.dead_first > MAX_DEAD_LETTERS {
            let _gone = tables.dead_letters().remove(&self.dead_first);
            self.dead_first += 1;
        }
    }

    /// Record that the message `seq` from `source` was applied here.
    pub fn delivered(&mut self, from: &XcallFrom) {
        let w = self.watermarks.entry(from.source.clone()).or_default();
        *w = (*w).max(from.seq);
        while self.watermarks.len() > MAX_WATERMARKS {
            let Some(lowest) = self
                .watermarks
                .iter()
                .min_by_key(|(_, s)| **s)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            let _gone = self.watermarks.remove(&lowest);
        }
    }

    /// Whether message `seq` from `source` was applied here already.
    #[must_use]
    pub fn seen(&self, from: &XcallFrom) -> bool {
        self.watermarks
            .get(&from.source)
            .is_some_and(|w| *w >= from.seq)
    }
}

/// The refs a delivery from `source` carries: `ids` as the app's records hold them now, or why
/// the message is dead-lettered instead.
pub fn delivery_refs(
    ids: &[String],
    blobs: &BlobTable,
    source: &str,
) -> Result<Vec<OutRef>, &'static str> {
    ids.iter()
        .map(|id| {
            let (raw, record) = sendable(id, blobs, source)?;
            let mark = record.mark(&raw).ok_or(UNRESOLVED_REF)?;
            Ok(OutRef {
                mark,
                sources: record.file.sources.clone(),
            })
        })
        .collect()
}

/// Why a message of `ids` from `source` could never be delivered, as the records hold them now.
pub fn undeliverable(ids: &[String], blobs: &BlobTable, source: &str) -> Option<&'static str> {
    ids.iter().find_map(|id| sendable(id, blobs, source).err())
}

/// The record of `id` when it is a file the app may send, and naming `source` too keeps it
/// within [`MAX_REF_SOURCES`] origins: not a run's log, nor held by a run.
fn sendable<'a>(
    id: &str,
    blobs: &'a BlobTable,
    source: &str,
) -> Result<([u8; 32], &'a BlobRecord), &'static str> {
    let raw = parse_hex32(id).ok_or(UNRESOLVED_REF)?;
    let record = (blobs.records.get(&raw))
        .filter(|r| !r.file.log && r.file.leaves())
        .ok_or(UNRESOLVED_REF)?;
    if sources_overflow(&blobs.records, &raw, &[source.to_owned()]) {
        return Err(TOO_MANY_ORIGINS);
    }
    Ok((raw, record))
}

/// Give each of a run's `xcalls` its budget. A run no xcall delivered (`incoming` is
/// `None`) starts a chain for each: [`MAX_XCALL_CHAIN`] apiece. A delivered message's run
/// had `incoming` deliveries, its own included: the rest is split evenly among its xcalls,
/// the first ones taking the remainder, so a chain never takes more than it started with,
/// however it fans out.
pub fn share_budget(incoming: Option<u32>, xcalls: &mut [XcallOut]) {
    let Some(budget) = incoming else {
        for x in xcalls.iter_mut() {
            x.budget = Some(MAX_XCALL_CHAIN);
        }
        return;
    };
    let Ok(n) = u32::try_from(xcalls.len()) else {
        return;
    };
    if n == 0 {
        return;
    }
    let left = budget.saturating_sub(1);
    let (each, extra) = (left / n, left % n);
    for (i, x) in (0_u32..).zip(xcalls.iter_mut()) {
        x.budget = Some(each + u32::from(i < extra));
    }
}

/// Exponential backoff after `attempts` failures: 200 ms doubling, at most
/// [`MAX_BACKOFF_MS`].
#[must_use]
pub fn backoff_ms(attempts: u32) -> u64 {
    200_u64
        .saturating_mul(1_u64 << attempts.min(16))
        .min(MAX_BACKOFF_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_watermark_only_moves_up() {
        let mut h = XcallHead::default();
        let from = |seq| XcallFrom {
            source: "a".into(),
            seq,
            budget: None,
        };
        assert!(!h.seen(&from(0)));
        h.delivered(&from(3));
        h.delivered(&from(1));
        assert!(h.seen(&from(3)));
        assert!(h.seen(&from(0)));
        assert!(!h.seen(&from(4)));
    }

    fn sends(n: usize) -> Vec<XcallOut> {
        let x = XcallOut {
            refs: Vec::new(),
            app: "a".into(),
            method: "m".into(),
            args: Value::Null,
            on_behalf_of: None,
            declared: None,
            budget: None,
        };
        vec![x; n]
    }

    fn budgets(incoming: Option<u32>, n: usize) -> Vec<u32> {
        let mut x = sends(n);
        share_budget(incoming, &mut x);
        x.iter().filter_map(|x| x.budget).collect()
    }

    /// The deliveries one message with `budget` leads to when every run it reaches sends
    /// `fanout` xcalls.
    fn deliveries(budget: u32, fanout: usize) -> u32 {
        if budget == 0 {
            return 0;
        }
        1 + budgets(Some(budget), fanout)
            .into_iter()
            .map(|b| deliveries(b, fanout))
            .sum::<u32>()
    }

    #[test]
    fn a_chain_never_takes_more_than_it_started_with() {
        assert_eq!(budgets(None, 2), [MAX_XCALL_CHAIN; 2]);
        assert_eq!(budgets(Some(MAX_XCALL_CHAIN), 1), [MAX_XCALL_CHAIN - 1]);
        assert_eq!(budgets(Some(8), 3), [3, 2, 2]);
        assert_eq!(budgets(Some(2), 3), [1, 0, 0]);
        assert_eq!(budgets(Some(0), 1), [0]);
        for fanout in [1, 2, 3, 100] {
            assert!(deliveries(MAX_XCALL_CHAIN, fanout) <= MAX_XCALL_CHAIN);
        }
        assert_eq!(deliveries(MAX_XCALL_CHAIN, 1), MAX_XCALL_CHAIN);
    }

    /// An outbox row and a delivery an earlier release wrote carry no budget: delivered,
    /// they start a chain.
    #[test]
    fn a_message_written_without_a_budget_reads_as_none() {
        let row: Outgoing = serde_json::from_value(serde_json::json!({
            "seq": 3, "app": "b", "method": "m", "args": null, "sentMs": 1,
        }))
        .expect("an earlier release's row");
        assert_eq!(row.budget, None);
        let from: XcallFrom = serde_json::from_value(serde_json::json!({
            "source": "a", "seq": 3,
        }))
        .expect("an earlier release's delivery");
        assert_eq!(from.budget, None);
        assert_eq!(budgets(from.budget, 1), [MAX_XCALL_CHAIN]);
    }

    #[test]
    fn backoff_grows_to_its_cap() {
        assert_eq!(backoff_ms(0), 200);
        assert_eq!(backoff_ms(1), 400);
        assert_eq!(backoff_ms(40), MAX_BACKOFF_MS);
    }
}
