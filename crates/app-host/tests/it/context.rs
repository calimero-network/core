//! What a run sees of its invocation: context, unique ids, clocks, randomness, `via`, logs.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use calimero_app_host::{
    Caller, HostCore, HostDenied, InvalidInvocation, Invocation, InvocationKind, Status, TimerCtx,
    Usage,
};

use crate::common::{base, core_for, event, inv, NoDirectory};

#[test]
fn unique_ids_are_term_seq_and_position() {
    let state = base(&[]);
    let call = inv(InvocationKind::Call);
    let mut host = core_for(&state, &call);
    assert_eq!(host.unique_id().unwrap(), "3.42.0");
    assert_eq!(host.unique_id().unwrap(), "3.42.1");
    assert_eq!(host.unique_id().unwrap(), "3.42.2");

    for kind in [
        InvocationKind::View,
        InvocationKind::Action,
        InvocationKind::Migrate,
    ] {
        let inv = inv(kind);
        let mut host = core_for(&state, &inv);
        assert!(matches!(host.unique_id(), Err(HostDenied(_))), "{kind:?}");
    }
}

#[test]
fn same_seed_same_randomness() {
    let state = base(&[]);
    let inv = inv(InvocationKind::Call);
    let mut one = core_for(&state, &inv);
    let mut two = core_for(&state, &inv);
    let (mut a, mut b) = ([0u8; 32], [0u8; 32]);
    one.random_fill(&mut a);
    two.random_fill(&mut b);
    assert_eq!(a, b);
    assert_ne!(a, [0u8; 32]);

    let view = self::inv(InvocationKind::View);
    let mut v1 = core_for(&state, &view);
    let mut v2 = core_for(&state, &view);
    v1.random_fill(&mut a);
    v2.random_fill(&mut b);
    assert_ne!(a, b, "views draw from the node's CSPRNG, not the seed");
}

#[test]
fn clocks_are_the_entry_timestamp() {
    let state = base(&[]);
    let inv = inv(InvocationKind::Call);
    let host = core_for(&state, &inv);
    assert_eq!(host.wall_ms(), 1_000);
    assert_eq!(host.monotonic_ns(), 1_000_000_000);
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(20) {}
    assert_eq!(host.wall_ms(), 1_000);
    assert_eq!(host.monotonic_ns(), 1_000_000_000);
}

#[test]
fn disabled_interfaces_refuse() {
    let state = base(&[]);
    let call = inv(InvocationKind::Call);
    let mut host = core_for(&state, &call);
    // A call starts an action; its key comes from the run's unique ids (term.seq.n).
    assert_eq!(
        host.start_action("enrich", b"{}"),
        Ok(Ok("a.3.42.0".to_owned()))
    );
    // Without the node's blob store an app has no blobs.
    assert_eq!(host.blobs_info(&"ab".repeat(32)), Ok(None));
    assert!(matches!(
        host.blobs_grant(&"ab".repeat(32), 60),
        Err(HostDenied(_))
    ));
    assert!(matches!(host.action_key(), Err(HostDenied(_))));
    assert!(matches!(host.action_view("m", b""), Err(HostDenied(_))));
    assert!(matches!(host.action_call("m", b""), Err(HostDenied(_))));
    assert!(matches!(host.rebuild_get(b"k"), Err(HostDenied(_))));
    assert!(matches!(host.rebuild_put(b"k", b"v"), Err(HostDenied(_))));

    let action = inv(InvocationKind::Action);
    let mut host = core_for(&state, &action);
    assert!(matches!(host.storage_get(b"k"), Err(HostDenied(_))));
    assert!(matches!(
        host.range_open(b"", b"", false),
        Err(HostDenied(_))
    ));

    let migrate = inv(InvocationKind::Migrate);
    let mut host = core_for(&state, &migrate);
    assert_eq!(host.storage_get(b"k"), Ok(None));
    assert!(matches!(host.storage_put(b"k", b"v"), Err(HostDenied(_))));
    assert!(matches!(host.org_role_strict("ada"), Err(HostDenied(_))));
}

#[test]
fn context_comes_from_the_invocation_and_directory() {
    let state = base(&[]);
    let inv = inv(InvocationKind::Call);
    let host = HostCore::new(
        "app-1",
        Arc::new(state.clone()),
        9,
        inv.clone(),
        Arc::new(NoDirectory),
    )
    .unwrap();
    assert_eq!(host.app_id(), "app-1");
    assert_eq!(host.app_owner(), "owner");
    assert_eq!(host.applied_index(), 9);
    assert_eq!(host.caller(), &Caller::Account("ada".to_owned()));
    assert_eq!(host.invocation().method, "m");
}

#[test]
fn host_core_is_send_and_static() {
    // wasmtime needs `Store<T: 'static>` and `Send` store data for wasi and async calls.
    assert_send_static::<HostCore>();
}

#[test]
fn timer_slot_must_match_the_kind() {
    let state = Arc::new(base(&[]));
    let dir = Arc::new(NoDirectory);
    let tick = Invocation {
        timer: None,
        ..inv(InvocationKind::Timer)
    };
    assert_eq!(
        HostCore::new("app", state.clone(), 0, tick, dir.clone()).err(),
        Some(InvalidInvocation::TimerWithoutSlot)
    );
    let mut call = inv(InvocationKind::Call);
    call.timer = Some(TimerCtx {
        scheduled_ms: 60_000,
        previous_ms: None,
    });
    assert_eq!(
        HostCore::new("app", state.clone(), 0, call, dir.clone()).err(),
        Some(InvalidInvocation::SlotOutsideTimer)
    );
    let mut tick = inv(InvocationKind::Timer);
    tick.timer = Some(TimerCtx {
        scheduled_ms: 60_000,
        previous_ms: Some(0),
    });
    let mut host = HostCore::new("app", state, 0, tick, dir).unwrap();
    assert_eq!(host.emit(event()), Ok(Ok(())));
}

#[test]
fn unique_ids_differ_across_runs_on_the_same_base() {
    // Two calls run against the same base and applied index, as two runs before either
    // commits would: the executor gives them different sequence numbers.
    let first = ids(3, 42);
    let second = ids(3, 43);
    assert!(
        first.iter().all(|id| !second.contains(id)),
        "{first:?} {second:?}"
    );
    assert_eq!(
        ids(3, 42),
        first,
        "the same term, seq and position are stable"
    );
    let next_term = ids(4, 42);
    assert!(first.iter().all(|id| !next_term.contains(id)));
}

/// `context.via`: only a person's call another app delivered (a delivery or a view whose
/// caller is an account or an API key) names the app it came through; anything else is the
/// node's mistake and refused before the run.
#[test]
fn only_a_persons_delivered_call_names_the_app_it_came_through() {
    let person = Caller::Account("bob".into());
    let key = Caller::ApiKey {
        key_id: "k1".into(),
        account: "bob".into(),
    };
    let state = BTreeMap::new();
    for kind in [InvocationKind::XcallDeliver, InvocationKind::View] {
        for caller in [person.clone(), key.clone()] {
            let mut i = inv(kind);
            i.caller = caller;
            let core = core_for(&state, &i)
                .with_via(Some("source".into()))
                .unwrap();
            assert_eq!(core.via(), Some("source"));
            assert_eq!(core_for(&state, &i).via(), None);
            let refused = core_for(&state, &i).with_via(Some(String::new()));
            assert_eq!(refused.err(), Some(InvalidInvocation::ViaOutsideXcall));
        }
        for not_a_person in [Caller::App("other".into()), Caller::System, Caller::Public] {
            let mut i = inv(kind);
            i.caller = not_a_person;
            let refused = core_for(&state, &i).with_via(Some("source".into()));
            assert_eq!(refused.err(), Some(InvalidInvocation::ViaOutsideXcall));
        }
    }
    // A person's own call, a timer and an action came through no app.
    let mut call = inv(InvocationKind::Call);
    call.caller = Caller::Account("alice".into());
    for i in [call, inv(InvocationKind::Action)] {
        let refused = core_for(&state, &i).with_via(Some("source".into()));
        assert_eq!(refused.err(), Some(InvalidInvocation::ViaOutsideXcall));
        assert!(core_for(&state, &i).with_via(None).is_ok());
    }
}

/// An app's log lines may hold user data, so a host keeps none unless its embedder
/// asks: a development node or a local run, never a production node.
#[test]
fn a_host_keeps_no_log_lines_unless_its_embedder_asks() {
    let state = base(&[]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    host.log("user typed: my secret diagnosis".to_owned());
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert!(
        out.logs.is_empty(),
        "a host nobody asked kept {:?}",
        out.logs
    );

    let mut host = core_for(&state, &inv).with_logs(true);
    host.log("kept".to_owned());
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.logs, ["kept"]);
}

fn assert_send_static<T: Send + 'static>() {}

fn ids(id_term: u64, id_seq: u64) -> Vec<String> {
    let state = base(&[(b"k", b"v")]);
    let mut inv = inv(InvocationKind::Call);
    inv.id_term = id_term;
    inv.id_seq = id_seq;
    let mut host = core_for(&state, &inv);
    (0..3).map(|_| host.unique_id().unwrap()).collect()
}
