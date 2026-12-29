//! Host calls pay fuel for the work they do (guest `tests/guests/host_work`): reads per byte,
//! refused arguments, stdout past a full log; and the search interface's stub.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use calimero_app_host::{
    stored_key, Budget, Engine, HostCore, InvocationKind, Outcome, Status, TrapKind,
    FUEL_HOST_CALL, FUEL_PER_BYTE, FUEL_STATE_ACCESS, GENERATION, SEARCH_MOVED,
};

use crate::common::{assert_ok, assert_trap, host, host_over, invocation, trap_kind, u64_at};
use crate::fixture::{heavy, Fixture};

/// A 64 KiB value under `big`, as the node's state holds it.
const BIG_VALUE_BYTES: usize = 64 << 10;

/// A run of the `host_work` guest's `method`, told to do its work `n` times, on an app
/// whose state holds the 64 KiB value `big`.
fn host_work(kind: InvocationKind, method: &str, n: u32) -> HostCore {
    let state = BTreeMap::from([(stored_key(GENERATION, b"big"), vec![1; BIG_VALUE_BYTES])]);
    host_over(invocation(kind, method, &n.to_le_bytes()), state)
}

/// A call's budget with the wall clock out of the way, so a run is judged on fuel alone: a
/// debug build on a loaded runner can take longer than a call's 2 s.
fn fuel_only(fuel: u64) -> Budget {
    Budget {
        fuel,
        wall_clock: Duration::from_secs(60),
        ..Budget::call()
    }
}

/// The count at the start of the guest's result, or zero if the run did not end `Ok`.
fn count(out: &Outcome) -> u64 {
    if out.status == Status::Ok {
        u64_at(&out.result, 0)
    } else {
        0
    }
}

/// A view that reads 64 MiB of state through `storage.get` pays for the host's work, so a
/// small budget runs out of fuel instead of finishing.
#[test]
fn reading_megabytes_of_state_costs_fuel() {
    let fx = Fixture::new();
    let app = fx.prepare("host_work");
    let budget = fuel_only(10_000_000);
    let reads = 1_000;
    let out = fx.engine.invoke(
        &app,
        host_work(InvocationKind::View, "reads", reads),
        budget,
    );
    assert_eq!(
        trap_kind(&out),
        Some(TrapKind::OutOfFuel),
        "{reads} reads of {BIG_VALUE_BYTES} bytes: status {:?}, the host handed over {} \
         bytes for {} fuel",
        out.status,
        count(&out),
        out.usage.fuel
    );
    assert_eq!(out.usage.fuel, budget.fuel);
}

/// A component built against the search interface still links, and every query answers that
/// search moved.
#[test]
fn a_component_importing_search_links_and_every_query_answers_it_moved() {
    let fx = Fixture::new();
    let app = fx.prepare("host_work");
    let out = fx.engine.invoke(
        &app,
        host_work(InvocationKind::View, "searches", 0),
        heavy(),
    );
    assert_ok(&out);
    assert_eq!(
        String::from_utf8_lossy(&out.result),
        format!("{SEARCH_MOVED}\n{SEARCH_MOVED}")
    );
}

/// One more read costs what the table says: the engine's base, a state access and a fuel
/// per byte of the key and the value, plus the guest's own loop step (well under 10,000).
#[test]
fn a_read_costs_what_the_fuel_table_says() {
    let fx = Fixture::new();
    let app = fx.prepare("host_work");
    let run = |reads: u32| {
        let host = host_work(InvocationKind::View, "reads", reads);
        let out = fx.engine.invoke(&app, host, Budget::call());
        assert_ok(&out);
        out.usage.fuel
    };
    let one_more = run(2) - run(1);
    let host = FUEL_HOST_CALL
        + FUEL_STATE_ACCESS
        + (b"big".len() + BIG_VALUE_BYTES) as u64 * FUEL_PER_BYTE;
    assert!(
        (host..host + 10_000).contains(&one_more),
        "one more read cost {one_more}; the table says {host} for the host"
    );
}

/// Fuel the host already charged is not spent again by the guest.
/// A view whose reads owe about nine tenths of its budget may then run only the last tenth
/// of guest code, not a whole budget more.
#[test]
fn a_guest_cannot_spend_fuel_its_host_calls_already_owe() {
    let fx = Fixture::new();
    let app = fx.prepare("host_work");
    // The last count `spin` printed before its run ended.
    let spun = |reads: u32| {
        let host = host_work(InvocationKind::View, "spin", reads).with_logs(true);
        let out = fx.engine.invoke(&app, host, fuel_only(50_000_000));
        assert_trap(&out, TrapKind::OutOfFuel);
        out.logs
            .iter()
            .rev()
            .find_map(|l| l.trim().parse::<u64>().ok())
            .unwrap_or(0)
    };
    let alone = spun(0);
    // About 67,500 fuel a read: 650 of them owe about 44M of the 50M, leaving the guest
    // about a tenth of the steps, never a whole budget's worth.
    let after_debt = spun(650);
    assert!(
        after_debt * 5 < alone,
        "the guest spun {after_debt} steps after owing ~44M of 50M fuel; {alone} alone"
    );
}

/// A host call pays for the bytes it is handed before it checks
/// them, so refused 32 MiB xcall arguments cost fuel.
#[test]
fn refused_xcall_arguments_cost_fuel() {
    let fx = Fixture::new();
    let app = fx.prepare("host_work");
    let out = fx.engine.invoke(
        &app,
        host_work(InvocationKind::Call, "refused", 100),
        fuel_only(Budget::call().fuel),
    );
    assert_eq!(
        trap_kind(&out),
        Some(TrapKind::OutOfFuel),
        "{:?}: {} xcalls of 32 MiB refused for {} fuel",
        out.status,
        count(&out),
        out.usage.fuel
    );
}

/// Stdout costs fuel per byte, also once the log is full and the
/// bytes are dropped.
#[test]
fn stdout_costs_fuel_after_the_log_is_full() {
    let fx = Fixture::new();
    let app = fx.prepare("host_work");
    // 16,384 writes of 64 KiB: 1 GiB.
    let out = fx.engine.invoke(
        &app,
        host_work(InvocationKind::Call, "shout", 16_384),
        fuel_only(Budget::call().fuel),
    );
    assert_eq!(
        trap_kind(&out),
        Some(TrapKind::OutOfFuel),
        "{:?}: {} bytes written to stdout for {} fuel",
        out.status,
        count(&out),
        out.usage.fuel
    );
}

/// An attempt ends at its first host call once its time is up, and before a stream call, which
/// waits on the runtime; a light one within its time ends as the run in full does.
#[test]
fn an_attempt_ends_at_a_late_or_a_waiting_host_call() {
    let fx = Fixture::new();
    let app = fx.prepare("host_work");
    let run = |kind, method: &str, until: Option<Instant>| {
        let host = host_work(kind, method, 1);
        let host = match until {
            Some(until) => host.with_attempt(until),
            None => host,
        };
        fx.engine.invoke(&app, host, heavy())
    };
    let far = Instant::now() + Duration::from_secs(60);

    assert_trap(
        &run(InvocationKind::View, "reads", Some(Instant::now())),
        TrapKind::HostDenied,
    );
    let (light, full) = (
        run(InvocationKind::View, "reads", Some(far)),
        run(InvocationKind::View, "reads", None),
    );
    assert_ok(&light);
    assert_eq!(
        (count(&light), light.usage.fuel),
        (count(&full), full.usage.fuel)
    );

    assert_trap(
        &run(InvocationKind::Call, "shout", Some(far)),
        TrapKind::HostDenied,
    );
    assert_ok(&run(InvocationKind::Call, "shout", None));
}

/// On an async worker, where waiting on the runtime panics, every WASI call that waits ends an
/// attempt before it does, and dropping a stream does not wait at all.
#[tokio::test]
async fn an_attempt_on_an_async_worker_ends_before_a_call_that_waits() {
    let fx = Fixture::new();
    let app = fx.prepare("waits");
    let far = Instant::now() + Duration::from_secs(60);
    let attempt = |method: &str| {
        let host = host(InvocationKind::Call, method, b"").with_attempt(far);
        fx.engine.invoke(&app, host, heavy())
    };
    for method in ["flush", "skip", "ready", "block", "poll", "udp"] {
        let out = attempt(method);
        assert_eq!(
            trap_kind(&out),
            Some(TrapKind::HostDenied),
            "{method}: {:?}",
            out.status
        );
    }
    assert_ok(&attempt("drop"));
}

/// Off the workers those calls do what they did.
#[test]
fn a_run_in_full_makes_the_calls_an_attempt_ends_before() {
    let fx = Fixture::new();
    let app = fx.prepare("waits");
    for method in ["flush", "skip", "ready", "block", "poll", "udp", "drop"] {
        assert_ok(&fx.call(&app, method, b""));
    }
}

/// `jobs.resume` and `files.create-typed` pay the base fuel of a host call and end a late
/// attempt, as every other host call that does work.
#[test]
fn the_last_calls_of_jobs_and_files_are_charged_too() {
    let fx = Fixture::new();
    let app = fx.prepare("waits");
    let late = host(InvocationKind::Call, "resume", b"").with_attempt(Instant::now());
    assert_trap(&fx.engine.invoke(&app, late, heavy()), TrapKind::HostDenied);
    let fuel = |method: &str| {
        let out = fx.call(&app, method, b"");
        assert_ok(&out);
        out.usage.fuel
    };
    let none = fuel("drop");
    for (method, owed) in [("resume", FUEL_STATE_ACCESS), ("typed", 0)] {
        let paid = fuel(method) - none.min(fuel(method));
        assert!(paid > owed + FUEL_HOST_CALL / 2, "{method} paid {paid}");
    }
}

/// An attempt holds no log line: writing one ends it.
#[test]
fn an_attempt_keeps_no_log_line() {
    let fx = Fixture::new();
    let app = fx.prepare("host_work");
    let far = Instant::now() + Duration::from_secs(60);
    let shout = || host_work(InvocationKind::Call, "shout", 1).with_logs(true);
    let out = fx.engine.invoke(&app, shout().with_attempt(far), heavy());
    assert_eq!(out.logs, Vec::<String>::new());
    let out = fx.engine.invoke(&app, shout(), heavy());
    assert!(!out.logs.is_empty());
}
