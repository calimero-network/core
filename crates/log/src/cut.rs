//! When a replica cuts its log, and how far: by the bytes the log takes, never by its entries.
//!
//! Every replica checks its own log ([`crate::snapshot_supervisor`]). One larger than its budget
//! ([`LogBudget`]) is cut to a little under it, but on the leader not past what a follower still
//! needs until the log takes [`HELD_BUDGETS`] budgets.
//!
//! Spec: [Replication](https://calimero-network.github.io/core/protocol/replication/#state-restarts-and-snapshots)

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// A log's budget is the state's size over this, within [`LogBudget`]'s bounds.
const STATE_PER_LOG: u64 = 5;
const LOG_BUDGET_MIN: u64 = 4 * 1024 * 1024;
const LOG_BUDGET_MAX: u64 = 256 * 1024 * 1024;
/// How many budgets a log may take while a follower is sent a snapshot or still needs entries.
const HELD_BUDGETS: u64 = 2;
/// A cut takes one budget over this off the log: small, since appends wait while it is measured.
const CUTS_PER_BUDGET: u64 = 8;
/// A follower is sent a file only this part of a budget old, or a new one: the rest of what a log
/// may hold is for the entries written while it is sent.
const FILE_AGES_PER_BUDGET: u64 = 4;
/// A follower that answered within this many election timeouts holds the log; one that is down
/// does not.
const REACHABLE_ELECTIONS: u32 = 4;
/// The entries kept behind the last snapshot while a size is being counted, as every release
/// before the budget did.
const UNCOUNTED_KEPT: u64 = 100;

pub(crate) fn reachable_within(config: &openraft::Config) -> Duration {
    Duration::from_millis(config.election_timeout_max) * REACHABLE_ELECTIONS
}

/// The bounds of the bytes a group's log may take before it is cut.
#[derive(Clone, Copy, Debug)]
pub struct LogBudget {
    pub min: u64,
    pub max: u64,
}

impl Default for LogBudget {
    fn default() -> Self {
        Self {
            min: LOG_BUDGET_MIN,
            max: LOG_BUDGET_MAX,
        }
    }
}

impl LogBudget {
    fn of(self, state_bytes: u64) -> u64 {
        (state_bytes / STATE_PER_LOG).clamp(self.min, self.max)
    }
}

/// A replica's log: the last index cut, the last applied, the last there is, and the bytes of
/// all entries after the cut.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Extent {
    pub purged: u64,
    pub applied: u64,
    pub last: u64,
    pub bytes: u64,
}

impl Extent {
    /// Where a cut leaves about `keep` bytes, by the average entry: no log is read for it, and
    /// the next checks put a wrong guess right.
    /// An entry not applied yet stays.
    fn leaving(self, keep: u64) -> u64 {
        let kept = scale(self.entries(), keep, self.bytes).min(self.entries());
        (self.last - kept).min(self.applied)
    }

    /// The bytes a snapshot taken now would let go, on top of one at `index`.
    fn applied_after(self, index: u64) -> u64 {
        scale(
            self.bytes,
            self.applied.saturating_sub(index),
            self.entries(),
        )
    }

    const fn entries(self) -> u64 {
        self.last.saturating_sub(self.purged)
    }
}

/// `n * part / whole`.
fn scale(n: u64, part: u64, whole: u64) -> u64 {
    let scaled = u128::from(n) * u128::from(part) / u128::from(whole.max(1));
    u64::try_from(scaled).unwrap_or(u64::MAX)
}

/// The entries from `after` on are still needed, and by whom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Hold {
    pub after: u64,
    pub why: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Cut {
    pub through: u64,
    /// The last snapshot is too old to bring the log under its budget: take one first.
    pub snapshot: bool,
    /// The hold this cut goes past, since the log outgrew it.
    pub broken: Option<Hold>,
}

/// The cut `log` needs now, if any. openraft cuts no further than `covered`, its last snapshot.
/// Every reason to keep entries longer is one of `holds`.
pub(crate) fn decide(
    log: Extent,
    state_bytes: u64,
    covered: u64,
    budget: LogBudget,
    holds: impl IntoIterator<Item = Hold>,
) -> Option<Cut> {
    let budget = budget.of(state_bytes);
    if log.bytes <= budget {
        return None;
    }
    let wanted = log.leaving(budget - budget / CUTS_PER_BUDGET);
    // One already cut past needs a snapshot whatever is kept now.
    let hold = holds
        .into_iter()
        .filter(|h| h.after >= log.purged)
        .min_by_key(|h| h.after);
    let through = hold.map_or(wanted, |h| {
        let most = log.leaving(budget.saturating_mul(HELD_BUDGETS));
        wanted.min(h.after.max(most))
    });
    let cut = through.min(covered);
    Some(Cut {
        through: cut,
        snapshot: through > covered && log.applied_after(covered) > budget,
        broken: hold.filter(|h| h.after < cut),
    })
}

/// Whether a snapshot file at `index` is too old to begin sending it to a follower.
pub(crate) fn too_old_to_send(
    log: Extent,
    state_bytes: u64,
    index: u64,
    budget: LogBudget,
) -> bool {
    log.applied_after(index) > budget.of(state_bytes) / FILE_AGES_PER_BUDGET
}

/// [`decide`] while a size is not known.
pub(crate) fn decide_uncounted(purged: u64, covered: u64) -> Option<Cut> {
    let through = covered.saturating_sub(UNCOUNTED_KEPT);
    (through > purged).then_some(Cut {
        through,
        snapshot: false,
        broken: None,
    })
}

/// The holds a group's cuts went past.
#[derive(Default)]
pub(crate) struct BrokenHolds {
    count: AtomicU64,
    through: AtomicU64,
}

impl BrokenHolds {
    /// Count a cut through `through`, unless one counted before is still to happen: openraft
    /// can put a purge off for seconds.
    pub(crate) fn note(&self, purged: u64, through: u64) -> bool {
        if self.through.load(Ordering::Relaxed) > purged {
            return false;
        }
        self.through.store(through, Ordering::Relaxed);
        let _before = self.count.fetch_add(1, Ordering::Relaxed);
        true
    }

    pub(crate) fn count(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    fn log(purged: u64, applied: u64, mib: u64) -> Extent {
        Extent {
            purged,
            applied,
            last: applied,
            bytes: mib * MIB,
        }
    }

    fn cut(log: Extent, state_mib: u64, covered: u64, holds: &[u64]) -> Option<Cut> {
        let why = "a test";
        let holds = holds.iter().map(|&after| Hold { after, why });
        decide(log, state_mib * MIB, covered, LogBudget::default(), holds)
    }

    #[test]
    fn a_budget_is_a_fifth_of_the_state_from_4_to_256_mib() {
        let of = |mib: u64| LogBudget::default().of(mib * MIB) / MIB;
        assert_eq!([of(0), of(100), of(100_000)], [4, 20, 256]);
    }

    #[test]
    fn a_log_over_its_budget_is_cut_to_a_little_under_it() {
        assert_eq!(cut(log(0, 1000, 4), 0, 1000, &[]), None);
        let c = cut(log(1000, 2000, 8), 0, 2000, &[]).unwrap();
        assert_eq!((c.through, c.snapshot, c.broken), (1563, false, None));
    }

    // The leader writes a file for every snapshot: one more a budget's worth of log, not a cut.
    #[test]
    fn a_snapshot_is_asked_for_once_the_log_after_the_last_is_over_the_budget() {
        let old = cut(log(0, 1000, 8), 0, 400, &[]).unwrap();
        assert_eq!((old.through, old.snapshot), (400, true));
        let recent = cut(log(0, 1000, 8), 0, 600, &[]).unwrap();
        assert_eq!((recent.through, recent.snapshot), (563, false));
    }

    #[test]
    fn a_file_a_quarter_of_a_budget_old_is_sent_and_an_older_one_is_not() {
        let old = |at| too_old_to_send(log(0, 1000, 4), 0, at, LogBudget::default());
        assert_eq!([old(1000), old(750), old(749)], [false, false, true]);
    }

    /// They are in the log's bytes, but neither a cut nor a snapshot rids the log of them.
    #[test]
    fn entries_not_applied_yet_ask_for_no_snapshot() {
        let tail = |applied| Extent {
            last: 2000,
            ..log(0, applied, 16)
        };
        let c = cut(tail(500), 0, 100, &[]).unwrap();
        assert_eq!((c.through, c.snapshot), (100, false));
        let c = cut(tail(900), 0, 100, &[]).unwrap();
        assert_eq!((c.through, c.snapshot), (100, true));
    }

    #[test]
    fn a_hold_keeps_the_log_up_to_twice_its_budget() {
        let held = cut(log(100, 1100, 8), 0, 1100, &[900, 300]).unwrap();
        assert_eq!((held.through, held.broken), (300, None));
        let past = cut(log(100, 1100, 16), 0, 1100, &[300]).unwrap();
        assert_eq!(past.through, 600, "down to the cap, not to the budget");
        assert_eq!(past.broken.unwrap().after, 300);
        // Cut past before: it needs a snapshot now, and holds nothing.
        let gone = cut(log(400, 1400, 8), 0, 1400, &[300]).unwrap();
        assert_eq!((gone.through, gone.broken), (963, None));
    }

    #[test]
    fn a_broken_hold_counts_once_however_long_its_cut_takes() {
        let broken = BrokenHolds::default();
        assert!(broken.note(100, 600));
        assert!(!broken.note(100, 650), "not cut yet");
        assert!(broken.note(600, 900));
        assert_eq!(broken.count(), 2);
    }

    #[test]
    fn an_empty_log_with_a_wrong_size_is_not_cut_past_its_end() {
        let c = cut(log(7, 7, 9), 0, 7, &[]).unwrap();
        assert_eq!((c.through, c.snapshot), (7, false));
    }
}
