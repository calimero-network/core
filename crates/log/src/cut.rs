//! When a replica cuts its log, and how far: by the bytes the log takes, never by its entries.
//!
//! Every replica checks its own log ([`crate::snapshot_supervisor`]). One larger than its budget
//! ([`LogBudget`]) is cut to a little under it, but on the leader not past what a follower still
//! needs until the log takes [`HELD_BUDGETS`] budgets, and nowhere past what a backup
//! ([`crate::backup_holds`]) still reads until its own limit.
//!
//! Spec: [Replication](https://calimero-network.github.io/core/protocol/replication/#state-restarts-and-snapshots)

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::types::Metrics;

/// A log's budget is the state's size over this, within [`LogBudget`]'s bounds.
const STATE_PER_LOG: u64 = 5;
const LOG_BUDGET_MIN: u64 = 4 * 1024 * 1024;
const LOG_BUDGET_MAX: u64 = 256 * 1024 * 1024;
/// How many budgets a log may take while a follower is sent a snapshot or still needs entries.
const HELD_BUDGETS: u64 = 2;
/// A cut takes one budget over this off the log: small, since appends wait while it is measured.
const CUTS_PER_BUDGET: u64 = 8;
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

    /// The log bytes up to which a follower's needs are honoured.
    pub(crate) fn held(self, state_bytes: u64) -> u64 {
        self.of(state_bytes).saturating_mul(HELD_BUDGETS)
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
    pub(crate) fn of(m: &Metrics, applied: u64, bytes: u64) -> Self {
        Self {
            purged: m.purged.map_or(0, |l| l.index),
            applied,
            last: m.last_log_index.unwrap_or(0).max(applied),
            bytes,
        }
    }

    /// Where a cut leaves about `keep` bytes, by the average entry: no log is read for it, and
    /// the next checks put a wrong guess right.
    /// An entry not applied yet stays.
    fn leaving(self, keep: u64) -> u64 {
        let kept = scale(self.entries(), keep, self.bytes).min(self.entries());
        (self.last - kept).min(self.applied)
    }

    /// The bytes a snapshot taken now would let go, on top of one at `index`.
    pub(crate) fn applied_after(self, index: u64) -> u64 {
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

/// Who still needs entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    /// A follower that is being sent a snapshot.
    Snapshot,
    Follower,
    Backup,
}

impl Reason {
    pub(crate) const ALL: [Self; 3] = [Self::Snapshot, Self::Follower, Self::Backup];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Snapshot => "snapshot",
            Self::Follower => "follower",
            Self::Backup => "backup",
        }
    }
}

/// The entries after `after` are still needed, which counts until the log takes `most` bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Hold {
    pub after: u64,
    /// Stays where it is until it ends, as a file being sent does.
    pub fixed: bool,
    pub most: u64,
    pub reason: Reason,
}

impl Hold {
    /// The furthest cut it allows.
    fn allows(self, log: Extent) -> u64 {
        self.after.max(log.leaving(self.most))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Cut {
    pub through: u64,
    /// The last snapshot is too old to bring the log under its budget: take one first.
    pub snapshot: bool,
    /// The holds this cut goes past, since the log outgrew them.
    pub broken: Vec<Hold>,
    /// The bytes kept for a backup alone.
    pub for_backup: u64,
}

/// The cut `log` needs now, if any. openraft cuts no further than `covered`, its last snapshot.
/// Every reason to keep entries longer is one of `holds`. `file_bytes` is what a snapshot writes
/// here: nothing on a replica that only records one.
pub(crate) fn decide(
    log: Extent,
    state_bytes: u64,
    file_bytes: u64,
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
    let holds = holds.into_iter().filter(|h| h.after >= log.purged);
    let holds: Vec<Hold> = holds.collect();
    // What is before a file goes first: large entries there would pass for ones after it.
    let ahead = holds.iter().filter(|h| h.fixed && h.after > log.purged);
    let bounded = ahead.map(|h| h.after).fold(wanted, u64::min);
    let (backup, others): (Vec<_>, Vec<_>) =
        holds.into_iter().partition(|h| h.reason == Reason::Backup);
    let lowest = |from: u64, holds: &[Hold]| holds.iter().fold(from, |at, h| at.min(h.allows(log)));
    let without = lowest(bounded, &others);
    let through = lowest(without, &backup);
    // Before a file the backup keeps the file's hold from ever ending too: all after counts for it.
    let kept = if through < without {
        lowest(wanted, &others) - through
    } else {
        0
    };
    let cut = through.min(covered);
    let broken = others.into_iter().chain(backup);
    Some(Cut {
        through: cut,
        // As if a backup held nothing, by the average entry, which it may make larger.
        snapshot: without > covered && log.applied_after(covered) > budget.max(file_bytes),
        broken: broken.filter(|h| h.after < cut).collect(),
        for_backup: scale(log.bytes, kept, log.entries()),
    })
}

/// What a file has to cover to be sent to a follower: with no more than a budget of log after it,
/// the transfer has another budget before its hold breaks. After one `sealed` for a follower any
/// file does until the log outgrew the state: transfers that keep failing cost no more than that.
pub(crate) fn fresh_from(
    log: Extent,
    state_bytes: u64,
    budget: LogBudget,
    sealed: Option<u64>,
) -> u64 {
    let budget = budget.of(state_bytes);
    if sealed.is_some_and(|at| log.applied_after(at) <= budget.max(state_bytes)) {
        return 0;
    }
    log.leaving(budget)
}

/// Whether the log after the last snapshot, at `index`, is long enough for the leader's next
/// regular one: each writes the whole state, and small entries alone make one due often.
pub(crate) fn is_long_after(log: Extent, state_bytes: u64, index: u64, budget: LogBudget) -> bool {
    log.applied_after(index) > budget.of(state_bytes).saturating_mul(HELD_BUDGETS)
}

/// [`decide`] while a size is not known: the state's, or that of `log`, which then says 0. Of the
/// holds only a `backup`'s counts, which needs the log's.
pub(crate) fn decide_uncounted(log: Extent, covered: u64, backup: Option<Hold>) -> Option<Cut> {
    let wanted = covered.saturating_sub(UNCOUNTED_KEPT);
    let backup = backup.filter(|h| h.after >= log.purged);
    let through = backup.map_or(wanted, |h| wanted.min(h.allows(log)));
    let for_backup = scale(log.bytes, wanted - through, log.entries());
    (through > log.purged || for_backup > 0).then(|| Cut {
        through,
        snapshot: false,
        broken: backup.into_iter().filter(|h| h.after < through).collect(),
        for_backup,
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

    #[derive(Debug, PartialEq)]
    struct Seen {
        through: u64,
        snapshot: bool,
        broken: Option<Hold>,
    }

    /// [`super::decide`] without a backup's hold, and the lowest hold it breaks.
    fn decide(
        log: Extent,
        state_bytes: u64,
        file_bytes: u64,
        covered: u64,
        budget: LogBudget,
        holds: impl IntoIterator<Item = Hold>,
    ) -> Option<Seen> {
        let cut = super::decide(log, state_bytes, file_bytes, covered, budget, holds)?;
        assert_eq!(cut.for_backup, 0);
        Some(Seen {
            through: cut.through,
            snapshot: cut.snapshot,
            broken: cut.broken.into_iter().min_by_key(|h| h.after),
        })
    }

    /// A follower's of a state of nothing, or of a `fixed` file being sent.
    fn hold(after: u64, fixed: bool) -> Hold {
        Hold {
            after,
            fixed,
            most: LogBudget::default().held(0),
            reason: if fixed {
                Reason::Snapshot
            } else {
                Reason::Follower
            },
        }
    }

    fn cut(log: Extent, state_mib: u64, covered: u64, holds: &[u64]) -> Option<Seen> {
        let budget = LogBudget::default();
        let most = budget.held(state_mib * MIB);
        let holds = holds.iter().map(|&after| Hold {
            most,
            ..hold(after, false)
        });
        decide(log, state_mib * MIB, 0, covered, budget, holds)
    }

    fn backup(after: u64) -> Hold {
        Hold {
            after,
            fixed: false,
            most: 256 * MIB,
            reason: Reason::Backup,
        }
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

    #[test]
    fn a_snapshot_is_asked_for_once_the_log_after_the_last_is_over_the_budget() {
        let old = cut(log(0, 1000, 8), 0, 400, &[]).unwrap();
        assert_eq!((old.through, old.snapshot), (400, true));
        let recent = cut(log(0, 1000, 8), 0, 600, &[]).unwrap();
        assert_eq!((recent.through, recent.snapshot), (563, false));
    }

    #[test]
    fn a_snapshot_that_writes_a_file_is_asked_for_once_the_log_outgrew_the_file() {
        let asked = |mib| {
            let (state, budget) = (100 * MIB, LogBudget::default());
            let c = decide(log(0, 1000, mib), state, state, 0, budget, []).unwrap();
            c.snapshot
        };
        assert_eq!([asked(30), asked(100), asked(101)], [false, false, true]);
        assert!(cut(log(0, 1000, 30), 100, 0, &[]).unwrap().snapshot);
    }

    #[test]
    fn a_regular_snapshot_waits_for_two_budgets_of_log() {
        let long = |mib| is_long_after(log(0, 1000, mib), 100 * MIB, 500, LogBudget::default());
        // Half of the log is after the snapshot, and a budget is 20 MiB.
        assert_eq!([long(80), long(81)], [false, true]);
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
    fn the_log_before_a_file_being_sent_goes_before_its_hold_breaks() {
        let sent = |log| decide(log, 0, 0, 1100, LogBudget::default(), [hold(300, true)]).unwrap();
        let first = sent(log(100, 1100, 16));
        assert_eq!((first.through, first.broken), (300, None));
        let kept = sent(log(300, 1100, 8));
        assert_eq!((kept.through, kept.broken), (300, None));
        let past = sent(log(300, 1100, 16));
        assert_eq!((past.through, past.broken.unwrap().after), (700, 300));
        // A follower behind the file loses its hold; the file keeps its own.
        let both = [hold(100, false), hold(300, true)];
        let budget = LogBudget::default();
        let slow = decide(log(100, 1100, 16), 0, 0, 1100, budget, both).unwrap();
        assert_eq!((slow.through, slow.broken.unwrap().after), (300, 100));
    }

    #[test]
    fn a_file_is_fresh_with_at_most_a_budget_of_log_after_it() {
        let from =
            |mib, state| fresh_from(log(0, 1000, mib), state * MIB, LogBudget::default(), None);
        assert_eq!([from(3, 0), from(8, 0)], [0, 500], "4 MiB at the least");
        assert_eq!(
            [from(16, 100), from(40, 100)],
            [0, 500],
            "a fifth of the state"
        );
    }

    #[test]
    fn after_a_file_sealed_for_a_follower_the_next_waits_until_the_log_outgrew_the_state() {
        // 1 MiB an entry: a budget of 20 MiB for a state of 100.
        let from = |state, sealed| {
            let log = log(0, 1000, 1000);
            fresh_from(log, state * MIB, LogBudget::default(), Some(sealed))
        };
        assert_eq!([from(100, 979), from(100, 900)], [0, 0]);
        assert_eq!(from(100, 899), 980);
        assert_eq!([from(0, 996), from(0, 995)], [0, 996], "a budget at least");
    }

    #[test]
    fn each_hold_counts_up_to_its_own_limit() {
        let follower = hold(300, false);
        let both = |log| {
            super::decide(
                log,
                0,
                0,
                log.applied,
                LogBudget::default(),
                [follower, backup(400)],
            )
        };
        // The follower's is broken by a log of 16 MiB, and the cut stops at the other.
        let c = both(log(100, 1100, 16)).unwrap();
        assert_eq!((c.through, c.broken), (400, vec![follower]));
        assert_eq!(
            c.for_backup,
            scale(16 * MIB, 200, 1000),
            "to 600 without it"
        );
        let c = both(log(100, 1100, 512)).unwrap();
        assert_eq!((c.through, c.broken), (600, vec![follower, backup(400)]));
    }

    #[test]
    fn beside_a_file_being_sent_a_backup_counts_only_what_it_keeps_itself() {
        let cut = |mib, from| {
            let holds = [hold(300, true), backup(from)];
            let log = log(100, 1100, mib);
            let c = super::decide(log, 0, 0, 1100, LogBudget::default(), holds).unwrap();
            assert_eq!(c.broken, vec![]);
            (c.through, c.for_backup)
        };
        let kept = |mib, to: u64| (150, scale(mib * MIB, to - 150, 1000));
        assert_eq!(cut(8, 150), kept(8, 300), "to 300 without it");
        // Past two budgets the file's hold would have ended without the backup's.
        assert_eq!(cut(40, 150), kept(40, 900), "to 900 without it");
        for mib in [8, 40] {
            assert_eq!(cut(mib, 400), (300, 0), "a file before it: {mib} MiB");
        }
    }

    #[test]
    fn a_backups_hold_puts_no_snapshot_off() {
        for (covered, asked) in [(400, true), (600, false)] {
            let c = super::decide(
                log(0, 1000, 8),
                0,
                0,
                covered,
                LogBudget::default(),
                [backup(100)],
            )
            .unwrap();
            assert_eq!((c.through, c.snapshot), (100, asked), "after {covered}");
        }
    }

    #[test]
    fn a_backup_holds_the_log_of_a_small_app_up_to_256_mib() {
        let held = |mib| {
            super::decide(
                log(100, 1100, mib),
                0,
                0,
                1100,
                LogBudget::default(),
                [backup(100)],
            )
        };
        let c = held(8).unwrap();
        assert_eq!((c.through, c.broken), (100, vec![]));
        let c = held(257).unwrap();
        assert_eq!((c.through, c.broken), (104, vec![backup(100)]));
    }

    /// Whatever the state takes, its size known or not: the log is kept up to the limit, and
    /// a check takes back what it grew past it.
    #[test]
    fn a_held_log_never_outgrows_its_hold() {
        const PER_MIB: u64 = 8;
        for (state_mib, most) in [(None, 256), (Some(0), 256), (Some(10_000), 512)] {
            let budget = LogBudget::default();
            let hold = Hold {
                most: budget.held(state_mib.unwrap_or(0) * MIB).max(256 * MIB),
                ..backup(1)
            };
            let (mut log, mut covered, mut largest) = (log(0, 0, 0), 0, 0);
            for _ in 0..3 * most {
                log.applied += PER_MIB;
                log.last = log.applied;
                log.bytes += MIB;
                largest = largest.max(log.bytes);
                let cut = match state_mib {
                    Some(mib) => super::decide(log, mib * MIB, 0, covered, budget, [hold]),
                    None => decide_uncounted(log, covered, Some(hold)),
                };
                // The state's rows are counted by nobody here: snapshots come by the entries.
                if state_mib.is_none() || cut.as_ref().is_some_and(|c| c.snapshot) {
                    covered = log.applied;
                }
                let through = cut.map_or(0, |c| c.through).max(log.purged);
                log.bytes -= (through - log.purged) * MIB / PER_MIB;
                log.purged = through;
            }
            assert!(
                (most * MIB..=(most + 2) * MIB).contains(&largest),
                "{state_mib:?}: {largest}"
            );
        }
    }

    #[test]
    fn a_log_not_counted_yet_is_kept_for_a_backup() {
        let cut = |mib: Option<u64>, hold| {
            let c = decide_uncounted(log(100, 1100, mib.unwrap_or(0)), 1000, hold)?;
            Some((c.through, c.broken.len(), c.for_backup))
        };
        assert_eq!(cut(None, None), Some((900, 0, 0)));
        assert_eq!(cut(None, Some(backup(300))), Some((300, 0, 0)));
        assert_eq!(cut(None, Some(backup(100))), None);
        assert_eq!(
            cut(None, Some(backup(99))),
            Some((900, 0, 0)),
            "cut past before"
        );
        let half = Some((100, 0, 80 * MIB));
        assert_eq!(
            cut(Some(100), Some(backup(100))),
            half,
            "800 of 1000 entries"
        );
        assert_eq!(
            cut(Some(512), Some(backup(300))),
            Some((600, 1, 153 * MIB + 629_145))
        );
        let low = Hold {
            most: 0,
            ..backup(300)
        };
        assert_eq!(cut(None, Some(low)), Some((900, 1, 0)));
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
