//! The node's ceilings on the operator's secrets, over a ledger held in memory.

use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

/// 2026-12-15 and 2027-01-02, Unix seconds.
const DEC: u64 = 1_797_292_800;
const JAN: u64 = 1_798_848_000;

/// A system state's limits and logged use, in memory.
#[derive(Default)]
struct Held {
    limits: Mutex<SecretLimits>,
    logged: Mutex<BTreeMap<Grantee, SecretUse>>,
    total: Mutex<Option<SecretUse>>,
}

impl Ledger for Held {
    fn read(&self, name: &str, grantees: &[Grantee], month: u32) -> Option<Read> {
        (name == "KEY").then(|| {
            let logged = self.logged.lock().unwrap();
            let used = grantees
                .iter()
                .map(|g| {
                    logged.get(g).map_or_else(
                        || SecretUse {
                            month,
                            ..SecretUse::default()
                        },
                        |u| u.in_month(month),
                    )
                })
                .collect();
            let total = self.total.lock().unwrap().as_ref().map_or_else(
                || SecretUse {
                    month,
                    ..SecretUse::default()
                },
                |u| u.in_month(month),
            );
            (self.limits.lock().unwrap().clone(), used, total)
        })
    }
}

fn app() -> Grantee {
    Grantee::App("A".into())
}

fn org() -> Grantee {
    Grantee::Org("O".into())
}

/// Ceilings over `held`, at the seconds `clock` holds.
fn ceilings(held: &Arc<Held>, clock: &Arc<AtomicU64>) -> Arc<Ceilings> {
    let clock = Arc::clone(clock);
    Arc::new(Ceilings::with_clock(
        held.clone(),
        Box::new(move || clock.load(Ordering::Relaxed)),
    ))
}

fn limits(requests: u64, units: &[(&str, u64)]) -> SecretLimits {
    SecretLimits {
        requests: Some(requests),
        units: units.iter().map(|(p, n)| ((*p).to_owned(), *n)).collect(),
        total: crate::system::SecretCap::default(),
    }
}

/// Every request a run sent carrying the secret counts, whether or not the app reports a
/// thing: past the limit the next is refused, for the grantee that reached it only.
#[test]
fn the_node_counts_every_request_sent_even_when_the_app_reports_nothing() {
    let held = Arc::new(Held::default());
    *held.limits.lock().unwrap() = limits(2, &[("tokens_in:*", 1_000)]);
    let c = ceilings(&held, &Arc::new(AtomicU64::new(DEC)));
    let mine = RunSpend::new(c.clone()).meter("KEY", vec![app(), org()]);
    for _ in 0..2 {
        mine.admit().unwrap();
        mine.sent();
    }
    assert_eq!(
        mine.admit().unwrap_err(),
        "2 requests a month for the instance"
    );
    let other = RunSpend::new(c.clone()).meter("KEY", vec![Grantee::App("B".into())]);
    other.admit().unwrap();
    let same_org = RunSpend::new(c).meter("KEY", vec![Grantee::App("C".into()), org()]);
    assert_eq!(
        same_org.admit().unwrap_err(),
        "2 requests a month for its organization",
        "another instance of the organization meets the organization's ceiling"
    );
}

/// What a run reports counts toward each limited secret it carried, whether it reported
/// before or after the request, under every pattern that covers the unit; what the log holds
/// adds to what this node has not logged.
#[test]
fn a_runs_reported_units_count_toward_the_secret_it_carried() {
    let held = Arc::new(Held::default());
    *held.limits.lock().unwrap() = limits(100, &[("tokens_in:*", 50), ("*", 200)]);
    let c = ceilings(&held, &Arc::new(AtomicU64::new(DEC)));
    let run = RunSpend::new(c.clone());
    let meter = run.meter("KEY", vec![app()]);
    run.reported("tokens_in:m", 20);
    meter.admit().unwrap();
    meter.sent();
    run.reported("tokens_out:m", 30);
    meter.admit().unwrap();
    run.reported("tokens_in:m", 30);
    assert_eq!(
        meter.admit().unwrap_err(),
        "50 of tokens_in:* a month for the instance"
    );
    let notes = c.take();
    assert_eq!(notes.len(), 1, "no total: only the grantee's line");
    assert_eq!(notes[0].use_.requests, 1);
    assert_eq!(
        notes[0].use_.units,
        [("*".to_owned(), 80), ("tokens_in:*".to_owned(), 50)].into()
    );

    // A run that never carried it adds nothing; logged use counts as much as local use.
    let idle = RunSpend::new(c.clone());
    idle.reported("tokens_in:m", 1_000);
    c.settle(true);
    assert!(c.take().is_empty());
    let fresh = RunSpend::new(c).meter("KEY", vec![app()]);
    fresh.admit().unwrap();
    held.logged.lock().unwrap().insert(
        app(),
        SecretUse {
            month: 202_612,
            requests: 100,
            units: BTreeMap::new(),
        },
    );
    assert_eq!(
        fresh.admit().unwrap_err(),
        "100 requests a month for the instance"
    );
}

/// A note that was not logged is pending again; while one is in flight it still counts and
/// no second is made. When the month turns, last month's use limits nothing.
#[test]
fn unlogged_use_still_counts_and_the_month_turning_starts_over() {
    let held = Arc::new(Held::default());
    *held.limits.lock().unwrap() = limits(1, &[]);
    let clock = Arc::new(AtomicU64::new(DEC));
    let c = ceilings(&held, &clock);
    let meter = RunSpend::new(c.clone()).meter("KEY", vec![app()]);
    meter.sent();
    let notes = c.take();
    assert_eq!(notes[0].use_.month, 202_612);
    assert!(meter.admit().is_err(), "in flight, it counts");
    assert!(c.take().is_empty(), "one note at a time");
    c.settle(false);
    assert!(meter.admit().is_err(), "pending again");
    assert_eq!(c.take().len(), 1);
    c.settle(true);
    meter.admit().unwrap();

    meter.sent();
    clock.store(JAN, Ordering::Relaxed);
    meter.admit().unwrap();
    meter.sent();
    let notes = c.take();
    assert_eq!(notes.len(), 1);
    assert_eq!((notes[0].use_.month, notes[0].use_.requests), (202_701, 1));
}

/// A secret with no limits, or none at all, is never refused.
#[test]
fn no_ceiling_refuses_nothing() {
    let held = Arc::new(Held::default());
    let c = ceilings(&held, &Arc::new(AtomicU64::new(DEC)));
    let meter = RunSpend::new(c.clone()).meter("KEY", vec![app()]);
    meter.sent();
    meter.admit().unwrap();
    assert!(
        c.take().is_empty(),
        "nothing kept for a secret with no ceiling"
    );
    RunSpend::new(c).meter("GONE", vec![app()]).admit().unwrap();
}

/// Per-grantee limits `requests`, and a total of `total` requests and `units` of `*`.
fn with_total(requests: u64, total: u64, units: u64) -> SecretLimits {
    SecretLimits {
        total: crate::system::SecretCap {
            requests: Some(total),
            units: [("*".to_owned(), units)].into(),
        },
        ..limits(requests, &[])
    }
}

/// Two organizations each under their own limit reach the secret's total together: both are
/// refused, and so is a third grantee that spent nothing, "for this secret"; the month turning
/// lets them through again.
#[test]
fn a_secrets_total_stops_every_grantee_once_they_reach_it_together() {
    let held = Arc::new(Held::default());
    *held.limits.lock().unwrap() = with_total(10, 3, 1_000);
    let clock = Arc::new(AtomicU64::new(DEC));
    let c = ceilings(&held, &clock);
    let org_a = RunSpend::new(c.clone()).meter("KEY", vec![Grantee::Org("A".into())]);
    let org_b = RunSpend::new(c.clone()).meter("KEY", vec![Grantee::Org("B".into())]);
    for meter in [&org_a, &org_b, &org_a] {
        meter.admit().unwrap();
        meter.sent();
    }
    for meter in [&org_a, &org_b] {
        assert_eq!(
            meter.admit().unwrap_err(),
            "3 requests a month for this secret"
        );
    }
    let third = RunSpend::new(c.clone()).meter("KEY", vec![Grantee::Org("C".into())]);
    assert_eq!(
        third.admit().unwrap_err(),
        "3 requests a month for this secret"
    );
    let notes = c.take();
    let total: Vec<_> = notes.iter().filter(|n| n.grantee.is_none()).collect();
    assert_eq!(total.len(), 1);
    assert_eq!(total[0].use_.requests, 3);
    clock.store(JAN, Ordering::Relaxed);
    third.admit().unwrap();
}

/// A run that reached the secret through a grant the per-grantee meter names none of (a kind
/// of grant it does not know) still counts toward the total, requests and units alike, and
/// meets it.
#[test]
fn a_grant_the_meter_does_not_name_still_counts_toward_the_total() {
    let held = Arc::new(Held::default());
    *held.limits.lock().unwrap() = with_total(10, 100, 50);
    let c = ceilings(&held, &Arc::new(AtomicU64::new(DEC)));
    let run = RunSpend::new(c.clone());
    let unnamed = run.meter("KEY", Vec::new());
    unnamed.admit().unwrap();
    unnamed.sent();
    run.reported("tokens_in:m", 50);
    assert_eq!(
        unnamed.admit().unwrap_err(),
        "50 of * a month for this secret"
    );
    let notes = c.take();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].grantee, None);
    assert_eq!(
        (
            notes[0].use_.requests,
            notes[0].use_.units.get("*").copied()
        ),
        (1, Some(50))
    );
}
