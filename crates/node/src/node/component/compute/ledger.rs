//! What this node owes the meter for the compute runs it drove: the signed usage of each attempt
//! whose report it verified and that held up, charged once the run's replicated record shows that
//! an entry this node built left that attempt behind.
//!
//! The record decides, never a proposal's answer: an entry whose answer was lost (a retry, a
//! conflict, a leader change) is charged when its node sees it applied, as a follower too. Which
//! node built an entry is read from the entry itself, so exactly one node charges each attempt:
//! a run's final by its `id_term` (the leader's term, which only one node leads), an attempt by
//! its assignment digest (the leader hashes the assignment it built, fresh keys in it).
//!
//! - An attempt the next attempt left behind is charged its signed usage by the node that
//!   committed the next one; with no such report it is counted as unaccounted instead.
//! - The final's attempt is charged by the node that built the final: the final's own usage
//!   when it carries the job's report (a job's outcome, or a `timeout` that carries the report
//!   of an attempt that ran to its wall cap, so the run's receipt states what was charged), else
//!   the signed usage this node holds for that attempt (a timeout by the deadline, a cancel, the
//!   quota, a final too large), else counted as unaccounted.
//!
//! A report that does not hold up (it names a log, cancels unasked, passes the caps, or its
//! outputs do not match or fit) is its job node's failure, not the payer's cost: the caller never
//! notes it, so its attempt is counted as unaccounted like a silent one.
//!
//! Not covered, so neither charged nor counted: a ledger whose run record is gone when it is
//! settled (pruned past the finished or ended job runs kept, or the app no longer hosted here),
//! which is dropped; and an attempt whose committed digest was pushed out past [`MAX_KEPT`]
//! digests this node proposed for the same attempt number.

use std::collections::{BTreeMap, BTreeSet};

use crate::component::RunRecord;
use crate::job_wire::ReportUsage;

/// Assignment digests remembered per attempt, and terms with a final per run: more than a run
/// ever has, a bound against a leader that never stops retrying. Past it the oldest is dropped,
/// and an entry of it that did commit is neither charged nor counted as unaccounted.
const MAX_KEPT: usize = 16;

/// What this node knows of one run that the meter may owe for.
#[derive(Debug, Default)]
pub(super) struct Ledger {
    /// The signed usage of each attempt whose report this node verified and that held up.
    signed: BTreeMap<u32, ReportUsage>,
    /// The assignment digests this node proposed for each attempt number.
    assigned: BTreeMap<u32, Vec<String>>,
    /// The terms (`id_term`) in which this node built a final for the run.
    final_terms: BTreeSet<u64>,
}

/// What settling ledgers charges an app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Charge {
    pub usage: ReportUsage,
    /// The run's final attempt was charged a signed report: one compute call.
    pub reported: bool,
    /// Attempts this node left behind with no signed report: usage nobody can know.
    pub unaccounted: u64,
}

impl Charge {
    fn add(&mut self, usage: &ReportUsage) {
        self.usage.cpu_micros = self.usage.cpu_micros.saturating_add(usage.cpu_micros);
        self.usage.gib_micros = self.usage.gib_micros.saturating_add(usage.gib_micros);
        self.usage.fuel = self.usage.fuel.saturating_add(usage.fuel);
    }

    /// Whether there is anything to count.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl Ledger {
    /// The job node of `attempt` signed that it used `usage`, in a report that held up.
    pub(super) fn signed(&mut self, attempt: u32, usage: ReportUsage) {
        let _prev = self.signed.insert(attempt, usage);
    }

    /// This node proposes `attempt` with the assignment whose digest is `digest`.
    pub(super) fn assigned(&mut self, attempt: u32, digest: &str) {
        let digests = self.assigned.entry(attempt).or_default();
        if !digests.iter().any(|d| d == digest) {
            digests.push(digest.to_owned());
        }
        if digests.len() > MAX_KEPT {
            let _oldest = digests.remove(0);
        }
    }

    /// This node builds a final for the run in `id_term`.
    pub(super) fn final_built(&mut self, id_term: u64) {
        let _new = self.final_terms.insert(id_term);
        while self.final_terms.len() > MAX_KEPT {
            let _oldest = self.final_terms.pop_first();
        }
    }

    /// Adds to `charge` what `rec` shows this node left behind and has not charged yet. Whether
    /// nothing is left to settle: the run ended.
    pub(super) fn settle(&mut self, rec: &RunRecord, charge: &mut Charge) -> bool {
        for (n, digests) in std::mem::take(&mut self.assigned) {
            match rec.attempt(n) {
                Some(a) if digests.contains(&a.assignment_digest) => {
                    if let Some(left) = n.checked_sub(1).filter(|left| *left > 0) {
                        self.leave(left, charge);
                    }
                }
                // Another leader's attempt: it settles the one before.
                Some(_) => {}
                None if rec.state.is_active() => {
                    let _pending = self.assigned.insert(n, digests);
                }
                // The run ended without it: it never committed.
                None => {}
            }
        }
        if rec.state.is_active() {
            return false;
        }
        let Some(end) = rec.final_.as_ref() else {
            return true;
        };
        // Taken: the final is settled once whoever asks again.
        if !std::mem::take(&mut self.final_terms).contains(&end.id_term) {
            return true;
        }
        if end.carries_report() {
            charge.add(&end.usage);
            charge.reported = true;
        } else if end.attempt > 0 {
            if let Some(usage) = self.signed.remove(&end.attempt) {
                charge.add(&usage);
                charge.reported = true;
            } else {
                charge.unaccounted = charge.unaccounted.saturating_add(1);
            }
        }
        true
    }

    /// Charges attempt `n`, which an entry this node built left behind.
    fn leave(&mut self, n: u32, charge: &mut Charge) {
        match self.signed.remove(&n) {
            Some(usage) => charge.add(&usage),
            None => charge.unaccounted = charge.unaccounted.saturating_add(1),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::component::{Attempt, FailedReason, Final, FinalOutcome};

    const DIGEST: [&str; 4] = ["d0", "d1", "d2", "d3"];

    fn usage(fuel: u64) -> ReportUsage {
        ReportUsage {
            cpu_micros: fuel * 10,
            gib_micros: fuel * 100,
            fuel,
        }
    }

    /// A record of `attempts` attempts, attempt `n` assigned with `DIGEST[n]`, active.
    fn record(attempts: u32) -> RunRecord {
        let mut rec: RunRecord = serde_json::from_value(json!({
            "run": "r", "method": "m", "args": "", "argsHash": "", "inputs": [],
            "caps": { "fuel": 1000, "memoryMib": 64, "wallSecs": 60 }, "resultMethod": "x",
            "bundle": "b", "caller": { "kind": "system" }, "owner": "o", "startTsMs": 0,
            "state": "running", "cancelRequested": false, "attempts": [], "final": null,
        }))
        .unwrap();
        for n in 1..=attempts {
            rec.attempts.push(Attempt {
                attempt: n,
                node: u64::from(n),
                job_key: String::new(),
                assignment_digest: DIGEST[n as usize].to_owned(),
                ts_ms: 0,
                job_attestation: None,
                owner: String::new(),
            });
        }
        rec
    }

    /// `rec` ended with `outcome` for its last attempt, by an entry of `id_term`.
    fn ended(
        mut rec: RunRecord,
        outcome: FinalOutcome,
        final_usage: u64,
        id_term: u64,
    ) -> RunRecord {
        rec.state = outcome.state();
        rec.final_ = Some(Final {
            attempt: u32::try_from(rec.attempts.len()).unwrap(),
            outcome,
            outputs: Vec::new(),
            usage: usage(final_usage),
            ts_ms: 0,
            id_term,
            id_seq: 1,
            message: String::new(),
            reported: outcome.carries_report(),
        });
        rec
    }

    fn failed(reason: FailedReason) -> FinalOutcome {
        FinalOutcome::Failed { reason }
    }

    /// Settles `ledger` against `rec`: what it charged and whether it is done.
    fn settle(ledger: &mut Ledger, rec: &RunRecord) -> (Charge, bool) {
        let mut charge = Charge::default();
        let done = ledger.settle(rec, &mut charge);
        (charge, done)
    }

    fn charged(fuel: u64, reported: bool, unaccounted: u64) -> Charge {
        let mut charge = Charge {
            reported,
            unaccounted,
            ..Charge::default()
        };
        if fuel > 0 {
            charge.add(&usage(fuel));
        }
        charge
    }

    /// The leader that built attempt 1 and then the final, holding `signed` for attempt 1.
    fn sole_leader(signed: Option<u64>) -> Ledger {
        let mut ledger = Ledger::default();
        ledger.assigned(1, DIGEST[1]);
        if let Some(fuel) = signed {
            ledger.signed(1, usage(fuel));
        }
        ledger.final_built(7);
        ledger
    }

    #[test]
    fn a_done_or_failed_run_is_charged_its_finals_usage_once() {
        for outcome in [
            FinalOutcome::Done,
            failed(FailedReason::Trap),
            failed(FailedReason::Fuel),
            failed(FailedReason::Cancelled),
        ] {
            let mut ledger = sole_leader(Some(5));
            assert_eq!(settle(&mut ledger, &record(1)), (Charge::default(), false));
            let rec = ended(record(1), outcome, 5, 7);
            assert_eq!(
                settle(&mut ledger, &rec),
                (charged(5, true, 0), true),
                "{outcome:?}"
            );
            assert_eq!(settle(&mut ledger, &rec), (Charge::default(), true), "once");
        }
    }

    #[test]
    fn a_leaders_end_is_charged_the_signed_usage_it_held_for_the_attempt() {
        // A `lost` final's attempt holds no signed usage: no report of it held up.
        for reason in [
            FailedReason::Timeout,
            FailedReason::Quota,
            FailedReason::TooLarge,
        ] {
            let mut ledger = sole_leader(Some(9));
            let rec = ended(record(1), failed(reason), 0, 7);
            assert_eq!(
                settle(&mut ledger, &rec),
                (charged(9, true, 0), true),
                "{reason:?}"
            );
        }
        let mut cancel = sole_leader(Some(4));
        let rec = ended(record(1), FinalOutcome::Cancelled, 0, 7);
        assert_eq!(settle(&mut cancel, &rec), (charged(4, true, 0), true));
    }

    #[test]
    fn a_timeout_that_carries_the_signed_report_is_charged_its_finals_usage_alone() {
        // The leader holds the wall-capped attempt's report (noted, and also noted again late
        // by the delete after the final): only the final's usage, the receipt's, is charged.
        let mut ledger = sole_leader(Some(9));
        let mut rec = ended(record(1), failed(FailedReason::Timeout), 9, 7);
        if let Some(end) = rec.final_.as_mut() {
            end.reported = true;
        }
        assert_eq!(settle(&mut ledger, &rec), (charged(9, true, 0), true));
        ledger.signed(1, usage(9));
        assert_eq!(settle(&mut ledger, &rec), (Charge::default(), true), "once");
    }

    #[test]
    fn a_leaders_end_with_no_signed_report_is_counted_unaccounted() {
        for outcome in [
            failed(FailedReason::Timeout),
            failed(FailedReason::Lost),
            FinalOutcome::Cancelled,
        ] {
            let mut ledger = sole_leader(None);
            let rec = ended(record(1), outcome, 0, 7);
            assert_eq!(
                settle(&mut ledger, &rec),
                (charged(0, false, 1), true),
                "{outcome:?}"
            );
        }
        // No attempt was ever made: nothing ran, nothing is owed or unknown.
        let mut refused = Ledger::default();
        refused.final_built(7);
        let rec = ended(record(0), failed(FailedReason::Refused), 0, 7);
        assert_eq!(settle(&mut refused, &rec), (Charge::default(), true));
    }

    #[test]
    fn every_attempt_left_behind_is_charged_by_the_node_that_built_the_next() {
        // Attempt 1 reported but did not hold up (not noted: unaccounted, like silence),
        // attempt 2's report held up but the state refused its final for good, attempt 3 is done.
        let mut ledger = Ledger::default();
        ledger.assigned(1, DIGEST[1]);
        ledger.assigned(2, DIGEST[2]);
        ledger.signed(2, usage(3));
        ledger.assigned(3, DIGEST[3]);
        ledger.signed(3, usage(8));
        ledger.final_built(7);
        assert_eq!(
            settle(&mut ledger, &record(2)),
            (charged(0, false, 1), false)
        );
        assert_eq!(
            settle(&mut ledger, &record(3)),
            (charged(3, false, 0), false)
        );
        let rec = ended(record(3), FinalOutcome::Done, 8, 7);
        assert_eq!(settle(&mut ledger, &rec), (charged(8, true, 0), true));
    }

    #[test]
    fn an_answer_lost_to_a_leader_change_is_charged_by_its_builder_and_only_by_it() {
        // A built attempt 1 and a final whose answer it lost; B took over holding the same report.
        let mut a = sole_leader(Some(6));
        let mut b = Ledger::default();
        b.signed(1, usage(6));
        b.final_built(8);
        let by_a = ended(record(1), FinalOutcome::Done, 6, 7);
        let total = [&mut a, &mut b].map(|l| settle(l, &by_a).0);
        assert_eq!(total, [charged(6, true, 0), Charge::default()]);

        // The same, but B's final stood.
        let (mut a, mut b) = (sole_leader(Some(6)), Ledger::default());
        b.signed(1, usage(6));
        b.final_built(8);
        let by_b = ended(record(1), failed(FailedReason::Timeout), 0, 8);
        let total = [&mut a, &mut b].map(|l| settle(l, &by_b).0);
        assert_eq!(total, [Charge::default(), charged(6, true, 0)]);
    }

    #[test]
    fn an_attempt_two_leaders_both_tried_to_follow_is_charged_by_the_one_that_committed() {
        let (mut a, mut b) = (Ledger::default(), Ledger::default());
        for (l, digest) in [(&mut a, "a-next"), (&mut b, DIGEST[2])] {
            l.assigned(1, DIGEST[1]);
            l.signed(1, usage(2));
            l.assigned(2, digest);
        }
        let rec = record(2);
        let total = [&mut a, &mut b].map(|l| settle(l, &rec).0);
        // Both held attempt 1 as committed by its digest; only B committed attempt 2.
        assert_eq!(total, [Charge::default(), charged(2, false, 0)]);
    }

    #[test]
    fn an_attempt_that_never_committed_charges_nothing_once_the_run_ended() {
        let mut ledger = Ledger::default();
        ledger.signed(1, usage(2));
        ledger.assigned(2, "never-committed");
        assert_eq!(settle(&mut ledger, &record(1)), (Charge::default(), false));
        let rec = ended(record(1), FinalOutcome::Done, 2, 9);
        assert_eq!(settle(&mut ledger, &rec), (Charge::default(), true));
    }
}
