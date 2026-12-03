//! Usage budgets of compute runs, in fuel and the jobs' own wall time: each attempt is granted
//! what is left up to its caps, holds that grant while it runs and is charged when its run ends
//! ([compute actions](https://calimero-network.github.io/core/protocol/compute-actions/)).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::runs::{RunCaps, RunRecord};

/// Fuel and wall time. Wall time is the total of the jobs' own (a job's cap is whole seconds),
/// not the clock's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Units {
    pub fuel: u64,
    pub wall_ms: u64,
}

impl Units {
    /// What a job with `caps` may use at most.
    #[must_use]
    pub fn of(caps: RunCaps) -> Self {
        Self {
            fuel: caps.fuel,
            wall_ms: u64::from(caps.wall_secs) * 1000,
        }
    }

    #[must_use]
    pub fn plus(self, o: Self) -> Self {
        Self {
            fuel: self.fuel.saturating_add(o.fuel),
            wall_ms: self.wall_ms.saturating_add(o.wall_ms),
        }
    }

    #[must_use]
    pub fn minus(self, o: Self) -> Self {
        Self {
            fuel: self.fuel.saturating_sub(o.fuel),
            wall_ms: self.wall_ms.saturating_sub(o.wall_ms),
        }
    }

    #[must_use]
    pub fn times(self, n: u32) -> Self {
        Self {
            fuel: self.fuel.saturating_mul(u64::from(n)),
            wall_ms: self.wall_ms.saturating_mul(u64::from(n)),
        }
    }

    /// The lower of each figure.
    #[must_use]
    pub fn min(self, o: Self) -> Self {
        Self {
            fuel: self.fuel.min(o.fuel),
            wall_ms: self.wall_ms.min(o.wall_ms),
        }
    }

    /// Whether `self` has at least as much of both as `need`.
    #[must_use]
    pub fn covers(self, need: Self) -> bool {
        self.fuel >= need.fuel && self.wall_ms >= need.wall_ms
    }

    #[must_use]
    pub fn is_zero(&self) -> bool {
        *self == Self::default()
    }

    /// As the run view shows it: decimal strings.
    #[must_use]
    pub fn view(self) -> Value {
        serde_json::json!({ "fuel": self.fuel.to_string(), "wallMs": self.wall_ms.to_string() })
    }

    /// What `view` wrote.
    #[must_use]
    pub fn from_view(v: &Value) -> Option<Self> {
        let n = |k: &str| v[k].as_str()?.parse().ok();
        Some(Self {
            fuel: n("fuel")?,
            wall_ms: n("wallMs")?,
        })
    }
}

/// A budget: the most its runs may use in all, what ended attempts were charged and what running
/// attempts hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Budget {
    pub max: Units,
    #[serde(default, skip_serializing_if = "Units::is_zero")]
    pub used: Units,
    #[serde(default, skip_serializing_if = "Units::is_zero")]
    pub held: Units,
}

impl Budget {
    #[must_use]
    pub fn new(max: Units) -> Self {
        Self {
            max,
            ..Self::default()
        }
    }

    /// What is left to grant.
    #[must_use]
    pub fn left(&self) -> Units {
        self.max.minus(self.used).minus(self.held)
    }

    /// `caps` cut to what is left, wall time in whole seconds; none when either figure is zero.
    #[must_use]
    pub fn grant(&self, caps: RunCaps) -> Option<RunCaps> {
        let left = self.left();
        let secs = u32::try_from(left.wall_ms / 1000).unwrap_or(u32::MAX);
        let granted = RunCaps {
            fuel: caps.fuel.min(left.fuel),
            wall_secs: caps.wall_secs.min(secs),
            ..caps
        };
        (granted.fuel > 0 && granted.wall_secs > 0).then_some(granted)
    }

    /// Whether every grant in `caps` is something of both figures and their sum fits what is
    /// left: apply's check of grants the leader computed.
    #[must_use]
    pub fn admits<'a>(&self, caps: impl IntoIterator<Item = &'a RunCaps>) -> bool {
        let mut sum = Units::default();
        for c in caps {
            if c.fuel == 0 || c.wall_secs == 0 {
                return false;
            }
            sum = sum.plus(Units::of(*c));
        }
        self.left().covers(sum)
    }

    /// An attempt granted `caps` started.
    pub fn hold(&mut self, caps: RunCaps) {
        self.held = self.held.plus(Units::of(caps));
    }

    /// Another attempt of a run granted `caps` holds one more grant; false, holding nothing, when
    /// what is left does not cover it.
    pub fn hold_retry(&mut self, caps: RunCaps) -> bool {
        let fits = self.left().covers(Units::of(caps));
        if fits {
            self.hold(caps);
        }
        fits
    }

    /// The run of `record` ended: it gives back every grant its attempts held and is charged
    /// [`charged_usage`].
    pub fn settle(&mut self, record: &RunRecord) {
        let held = Units::of(record.caps).times(grants_held(record));
        self.held = self.held.minus(held);
        self.used = self.used.plus(charged_usage(record));
    }
}

/// How many grants a run holds: one for its first attempt and one more for each retry.
pub(super) fn grants_held(record: &RunRecord) -> u32 {
    u32::try_from(record.attempts.len())
        .unwrap_or(u32::MAX)
        .max(1)
}

/// What a run that ended is charged, each attempt cut to its grant. Only a last attempt whose
/// final carries its job node's signed report is charged what it used (wall time between the
/// logged entries, as a report has no wall figure); every other attempt may have run to its caps
/// on its job node, so it is charged its whole grant.
#[must_use]
pub fn charged_usage(record: &RunRecord) -> Units {
    let granted = Units::of(record.caps);
    let Some(done) = &record.final_ else {
        return granted.times(grants_held(record));
    };
    let Some((last, earlier)) = record.attempts.split_last() else {
        // Never assigned: no job node ran it.
        return Units::default();
    };
    let charged = granted.times(u32::try_from(earlier.len()).unwrap_or(u32::MAX));
    if !done.carries_report() {
        return charged.plus(granted);
    }
    let from = if earlier.is_empty() {
        record.start_ts_ms.min(last.ts_ms)
    } else {
        last.ts_ms
    };
    charged.plus(Units {
        fuel: done.usage.fuel.min(granted.fuel),
        wall_ms: done.ts_ms.saturating_sub(from).min(granted.wall_ms),
    })
}

#[cfg(test)]
mod tests {
    use calimero_log::Bytes;

    use super::*;
    use crate::component::runs::{Attempt, FailedReason, Final, FinalOutcome};
    use crate::job_wire::ReportUsage;
    use crate::types::Caller;

    const CAPS: RunCaps = RunCaps {
        fuel: 100,
        memory_mib: 64,
        wall_secs: 30,
    };

    fn budget(fuel: u64, wall_ms: u64) -> Budget {
        Budget::new(Units { fuel, wall_ms })
    }

    /// Grants one run after another until the budget grants none, holding each.
    fn grants(mut b: Budget, caps: RunCaps) -> Vec<RunCaps> {
        let mut out = Vec::new();
        while let Some(g) = b.grant(caps) {
            b.hold(g);
            out.push(g);
        }
        out
    }

    fn attempt(ts_ms: u64) -> Attempt {
        Attempt {
            attempt: 1,
            node: 1,
            job_key: String::new(),
            assignment_digest: String::new(),
            ts_ms,
            job_attestation: None,
        }
    }

    /// A run granted `caps` that started at 0, made attempts at `attempts` and ended at `end`.
    fn ended(
        caps: RunCaps,
        attempts: &[u64],
        outcome: FinalOutcome,
        fuel: u64,
        end: u64,
    ) -> RunRecord {
        RunRecord {
            run: "r".into(),
            method: "m".into(),
            args: Bytes(Vec::new()),
            args_hash: String::new(),
            inputs: Vec::new(),
            caps,
            result_method: String::new(),
            bundle: String::new(),
            compute_bundle: None,
            caller: Caller::System,
            owner: String::new(),
            start_ts_ms: 0,
            state: outcome.state(),
            cancel_requested: false,
            attempts: attempts.iter().map(|t| attempt(*t)).collect(),
            final_: Some(Final {
                attempt: u32::try_from(attempts.len()).unwrap(),
                outcome,
                outputs: Vec::new(),
                usage: ReportUsage {
                    cpu_micros: 0,
                    gib_micros: 0,
                    fuel,
                },
                ts_ms: end,
                id_term: 0,
                id_seq: 0,
                message: String::new(),
                reported: false,
            }),
            pipeline: None,
            group: None,
            cache_key: None,
            pool: None,
            log: None,
        }
    }

    #[test]
    fn each_run_is_granted_what_is_left_of_the_fuel() {
        let fuel: Vec<u64> = grants(budget(350, u64::MAX), CAPS)
            .iter()
            .map(|g| g.fuel)
            .collect();
        assert_eq!(
            fuel,
            [100, 100, 100, 50],
            "three full grants and what is left"
        );
    }

    #[test]
    fn each_run_is_granted_what_is_left_of_the_wall_time_in_whole_seconds() {
        let wall: Vec<u32> = grants(budget(u64::MAX, 100_500), CAPS)
            .iter()
            .map(|g| g.wall_secs)
            .collect();
        assert_eq!(wall, [30, 30, 30, 10], "500 ms left unspent");
    }

    #[test]
    fn what_was_used_or_is_held_is_not_left_to_grant() {
        let mut b = budget(350, u64::MAX);
        b.used.fuel = 100;
        b.held.fuel = 50;
        assert_eq!(grants(b, CAPS).len(), 2, "350 less 100 used and 50 held");
    }

    #[test]
    fn a_grant_of_no_fuel_or_under_a_second_is_none() {
        assert_eq!(budget(0, 60_000).grant(CAPS), None);
        assert_eq!(budget(1_000, 999).grant(CAPS), None);
        assert_eq!(
            budget(u64::MAX, u64::MAX).grant(CAPS),
            Some(CAPS),
            "caps cut nothing"
        );
    }

    #[test]
    fn apply_admits_grants_only_while_their_sum_fits_and_none_is_empty() {
        let b = budget(250, 60_000);
        assert!(b.admits(&[CAPS, CAPS]));
        assert!(!b.admits(&[CAPS, CAPS, CAPS]), "300 fuel over 250");
        let empty = RunCaps { fuel: 0, ..CAPS };
        assert!(!b.admits(&[empty]), "a run that could not run");
        assert!(!budget(1_000, 59_000).admits(&[CAPS, CAPS]), "wall over");
    }

    #[test]
    fn a_retry_holds_another_grant_only_while_one_is_left() {
        let mut b = budget(150, u64::MAX);
        b.hold(CAPS);
        assert!(!b.hold_retry(CAPS), "50 left, a grant is 100");
        assert_eq!(b.held.fuel, 100, "a refused retry holds nothing");
        b.max.fuel = 200;
        assert!(b.hold_retry(CAPS));
        assert_eq!(b.held.fuel, 200);
    }

    #[test]
    fn runs_ending_out_of_order_give_back_every_grant_and_are_charged_what_they_used() {
        let mut b = budget(1_000, u64::MAX);
        for _ in 0..3 {
            b.hold(CAPS);
        }
        for (fuel, end) in [(40, 5_000), (70, 9_000), (10, 2_000)] {
            b.settle(&ended(CAPS, &[1_000], FinalOutcome::Done, fuel, end));
        }
        assert!(b.held.is_zero(), "{b:?}");
        assert_eq!(b.used.fuel, 120);
        assert_eq!(
            b.used.wall_ms,
            5_000 + 9_000 + 2_000,
            "from the run's start, so the wait for a job node counts"
        );
    }

    #[test]
    fn a_lost_timed_out_or_cancelled_run_is_charged_its_whole_grant() {
        for reason in [FailedReason::Lost, FailedReason::Timeout] {
            let r = ended(CAPS, &[0], FinalOutcome::Failed { reason }, 5, 90_000);
            assert_eq!(charged_usage(&r), Units::of(CAPS), "{reason:?}");
        }
        let r = ended(CAPS, &[0], FinalOutcome::Cancelled, 5, 1_000);
        assert_eq!(charged_usage(&r), Units::of(CAPS));
    }

    #[test]
    fn a_timeout_its_job_node_reported_is_charged_what_it_used() {
        let reason = FailedReason::Timeout;
        let mut r = ended(CAPS, &[0], FinalOutcome::Failed { reason }, 5, 20_000);
        r.final_.as_mut().unwrap().reported = true;
        assert_eq!(
            charged_usage(&r),
            Units {
                fuel: 5,
                wall_ms: 20_000
            }
        );
    }

    #[test]
    fn every_attempt_is_charged_and_each_retry_gives_back_its_own_grant() {
        let mut b = budget(1_000, u64::MAX);
        b.hold(CAPS);
        assert!(b.hold_retry(CAPS));
        let r = ended(CAPS, &[0, 10_000], FinalOutcome::Done, 20, 13_000);
        b.settle(&r);
        assert!(b.held.is_zero(), "{b:?}");
        assert_eq!(
            b.used,
            Units {
                fuel: 120,
                wall_ms: 33_000
            },
            "the first attempt's whole grant"
        );
    }

    #[test]
    fn a_run_that_never_reached_a_job_node_is_charged_nothing() {
        let mut b = budget(1_000, u64::MAX);
        b.hold(CAPS);
        let r = ended(
            CAPS,
            &[],
            FinalOutcome::Failed {
                reason: FailedReason::NotGranted,
            },
            0,
            5_000,
        );
        b.settle(&r);
        assert_eq!(b, budget(1_000, u64::MAX));
    }

    #[test]
    fn reported_fuel_is_cut_to_the_grant() {
        let r = ended(CAPS, &[0], FinalOutcome::Done, 10_000, 1_000);
        assert_eq!(charged_usage(&r).fuel, CAPS.fuel);
    }
}
