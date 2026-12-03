//! The host core's policy, overlay and determinism rules.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use calimero_app_host::{
    stored_key, Abi, Audience, Budget, Caller, Directory, Event, HostCore, HostDenied,
    InvalidInvocation, Invocation, InvocationKind, KeyValue, MethodKind, OrgRole, PrepareError,
    RunLimit, RunLimitKind, Status, TimerCtx, Usage, EMIT_BAD_AUDIENCE, EMIT_DATA_TOO_LARGE,
    EMIT_FOREIGN_ORG, EMIT_NAME_TOO_LONG, EMIT_TOO_MANY, EMIT_TOO_MANY_ACCOUNTS, EMIT_UNKNOWN_TEAM,
    GENERATION, MAX_AUDIENCE_ACCOUNTS, MAX_EVENTS, MAX_EVENT_DATA_BYTES, MAX_EVENT_NAME_BYTES,
    MAX_KEY_BYTES, MAX_RANGE_BATCH, MAX_RANGE_BATCH_BYTES, MAX_RUN_BYTES, MAX_WRITES,
    SUPPORTED_ABI_VERSIONS,
};
use calimero_app_host::{
    subcall_key, ActionHost, HttpHost, HttpRequest, HttpResponse, TrapKind,
    DEFAULT_ACTION_WALL_SECS, MAX_ACTION_WALL_SECS, WALL_CLOCK_EXCEEDED,
};
use calimero_app_host::{BlobHost, BlobInfo, BLOB_REF_TAG, MAX_GRANT_TTL_SECS};
use calimero_app_host::{ComputeCtx, CRYPTO_DATA_TOO_LARGE, MAX_CRYPTO_DATA_BYTES};
use calimero_app_host::{SearchHost, SearchMode, SearchPage, SearchQuery, MAX_SEARCH_LIMIT};
use calimero_app_host::{SystemRead, MAX_SYSTEM_READS};
use calimero_app_host::{MAX_XCALLS, XCALL_BAD_TARGET, XCALL_TOO_MANY};
use serde_json::json;

struct NoDirectory;

impl Directory for NoDirectory {
    fn org(&self) -> Option<String> {
        None
    }
    fn app_owner(&self) -> String {
        "owner".to_owned()
    }
    fn org_role(&self, _account: &str) -> Option<OrgRole> {
        None
    }
    fn in_team(&self, _account: &str, _team: &str) -> bool {
        false
    }
    fn team_exists(&self, _team: &str) -> bool {
        false
    }
    fn orgs_of(&self, _account: &str) -> Vec<(String, OrgRole)> {
        Vec::new()
    }
}

fn inv(kind: InvocationKind) -> Invocation {
    Invocation {
        kind,
        method: "m".to_owned(),
        args: Vec::new(),
        caller: Caller::Account("ada".to_owned()),
        entry_ts_ms: 1_000,
        id_term: 3,
        id_seq: 42,
        seed: [7; 32],
        timer: None,
        compute: None,
    }
}

fn core_for(state: &BTreeMap<Vec<u8>, Vec<u8>>, inv: &Invocation) -> HostCore {
    HostCore::new(
        "app",
        Arc::new(state.clone()),
        0,
        inv.clone(),
        Arc::new(NoDirectory),
    )
    .unwrap()
}

fn base(entries: &[(&[u8], &[u8])]) -> BTreeMap<Vec<u8>, Vec<u8>> {
    entries
        .iter()
        .map(|(k, v)| (stored_key(GENERATION, k), v.to_vec()))
        .collect()
}

fn cbor(n: i64) -> Vec<u8> {
    calimero_cbor::to_vec(&n).unwrap()
}

fn event() -> Event {
    Event {
        name: "e".to_owned(),
        data: Vec::new(),
        audience: Audience::All,
    }
}

#[test]
fn view_writes_are_denied() {
    let state = base(&[]);
    let inv = inv(InvocationKind::View);
    let mut host = core_for(&state, &inv);
    assert!(matches!(host.storage_put(b"k", b"v"), Err(HostDenied(_))));
    assert!(matches!(host.storage_delete(b"k"), Err(HostDenied(_))));
    assert!(matches!(host.storage_add(b"k", 1), Err(HostDenied(_))));
    assert!(matches!(host.emit(event()), Err(HostDenied(_))));
    assert!(matches!(host.start_action("a", b""), Err(HostDenied(_))));
    assert_eq!(host.storage_get(b"k"), Ok(None));
}

/// The write past `MAX_WRITES` is a soft error naming the limit and the write's number,
/// not a trap, and nothing of it is kept; the trapping `put` of components built before
/// WIT 0.5.7 keeps its old detail (`RunLimit::denied`).
#[test]
fn the_write_after_ten_thousand_is_a_soft_error_with_its_number() {
    let state = base(&[]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    for i in 0..MAX_WRITES {
        host.storage_put(&i.to_be_bytes(), b"v").unwrap().unwrap();
    }
    assert_eq!(MAX_WRITES, 10_000);
    let over = RunLimit {
        limit: RunLimitKind::Writes,
        max: 10_000,
        attempted: 10_001,
    };
    assert_eq!(host.storage_put(b"one-more", b"v"), Ok(Err(over)));
    assert_eq!(host.storage_delete(b"one-more"), Ok(Err(over)));
    assert_eq!(host.storage_add(b"one-more", 1), Ok(Err(over)));
    assert_eq!(
        over.denied(),
        HostDenied("more than 10,000 writes in one run".to_owned())
    );
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.diff.len(), 10_000);
    assert!(out.diff.iter().all(|w| !w.key.ends_with(b"one-more")));
}

/// A run's writes are counted as they are made and refused at the host call once they
/// pass `MAX_RUN_BYTES`, so host memory never holds more than that. The refusal is a soft
/// error with the run's total, which the guest can handle.
#[test]
fn bytes_written_past_the_run_cap_are_refused_at_the_call() {
    assert_eq!(MAX_RUN_BYTES, 1024 * 1024);
    let state = base(&[]);
    let inv = inv(InvocationKind::Call);
    let bytes = |attempted: usize| RunLimit {
        limit: RunLimitKind::Bytes,
        max: MAX_RUN_BYTES as u64,
        attempted: attempted as u64,
    };

    // One value larger than the cap: refused, nothing kept.
    let mut host = core_for(&state, &inv);
    let big = vec![0u8; MAX_RUN_BYTES + 1];
    assert_eq!(
        host.storage_put(b"k", &big),
        Ok(Err(bytes(MAX_RUN_BYTES + 2)))
    );
    assert_eq!(
        bytes(MAX_RUN_BYTES + 2).denied(),
        HostDenied("entry too large".to_owned())
    );
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert!(out.diff.is_empty());

    // Overwriting one key: every version counts (the overlay keeps them all).
    let mut host = core_for(&state, &inv);
    let chunk = vec![1u8; 64 * 1024];
    let mut accepted = 0usize;
    let refused = loop {
        match host.storage_put(b"k", &chunk) {
            Ok(Ok(())) => accepted += 1,
            Ok(Err(limit)) => break limit,
            Err(e) => panic!("trapped: {e:?}"),
        }
        assert!(accepted <= MAX_RUN_BYTES / chunk.len(), "never refused");
    };
    assert_eq!(accepted, MAX_RUN_BYTES / (chunk.len() + 1));
    assert_eq!(refused, bytes((accepted + 1) * (chunk.len() + 1)));

    // Event names and data count too, as do `add` and `delete` keys; an event past the cap
    // is the soft string with the total.
    let mut host = core_for(&state, &inv);
    host.storage_put(b"k", &vec![2u8; MAX_RUN_BYTES - 64])
        .unwrap()
        .unwrap();
    let mut e = event();
    e.data = vec![b'x'; 128];
    let name = e.name.len();
    assert_eq!(
        host.emit(e),
        Ok(Err(format!(
            "entry too large: the run would write {} bytes, over {MAX_RUN_BYTES}",
            MAX_RUN_BYTES - 63 + name + 128
        )))
    );
    assert_eq!(
        host.storage_add(&[3u8; 64], 1),
        Ok(Err(bytes(MAX_RUN_BYTES - 63 + 64 + 1)))
    );
    assert_eq!(
        host.storage_delete(&[4u8; 64]),
        Ok(Err(bytes(MAX_RUN_BYTES - 63 + 64)))
    );
    host.storage_delete(b"small").unwrap().unwrap();
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.diff.len(), 2);
    assert!(out.events.is_empty());
}

/// An event's audience is kept with it, so its account strings count against the run's
/// bytes, and one event names at most `MAX_AUDIENCE_ACCOUNTS` accounts: 100 events, each
/// naming one 1 MiB account, must not all be kept.
#[test]
fn audience_accounts_count_against_the_run_and_are_capped() {
    let state = base(&[]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let huge = "a".repeat(MAX_RUN_BYTES);
    let mut kept = 0usize;
    for _ in 0..100 {
        let mut e = event();
        e.audience = Audience::Accounts(vec![huge.clone()]);
        match host.emit(e) {
            Ok(Ok(())) => kept += huge.len(),
            Ok(Err(soft)) if soft.starts_with("entry too large: ") => break,
            other => panic!("not the run-bytes soft error: {other:?}"),
        }
    }
    assert!(kept <= MAX_RUN_BYTES, "kept {kept} bytes of audience");
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert!(out.events.is_empty());

    // Small accounts add up too: the run's budget is shared with writes.
    let mut host = core_for(&state, &inv);
    host.storage_put(b"k", &vec![0u8; MAX_RUN_BYTES - 32])
        .unwrap()
        .unwrap();
    let mut e = event();
    e.audience = Audience::Accounts(vec!["x".repeat(64)]);
    assert!(matches!(host.emit(e), Ok(Err(soft)) if soft.starts_with("entry too large: ")));

    // The count cap is a soft error; at the cap the event is kept.
    let mut host = core_for(&state, &inv);
    let mut e = event();
    e.audience = Audience::Accounts((0..=MAX_AUDIENCE_ACCOUNTS).map(|i| i.to_string()).collect());
    assert_eq!(host.emit(e), Ok(Err(EMIT_TOO_MANY_ACCOUNTS.to_owned())));
    assert_eq!(EMIT_TOO_MANY_ACCOUNTS, "too many audience accounts");
    let mut e = event();
    e.audience = Audience::Accounts((0..MAX_AUDIENCE_ACCOUNTS).map(|i| i.to_string()).collect());
    assert_eq!(host.emit(e), Ok(Ok(())));
}

#[test]
fn failed_status_drops_diff_and_events() {
    let state = base(&[]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    host.storage_put(b"k", b"v").unwrap().unwrap();
    host.emit(event()).unwrap().unwrap();
    let mut host = host.with_logs(true);
    host.log("kept".to_owned());
    let out = host.finish(
        Status::AppError {
            code: "Nope".to_owned(),
            message: String::new(),
        },
        b"\"err\"".to_vec(),
        Usage::default(),
    );
    assert!(out.diff.is_empty());
    assert!(out.events.is_empty());
    assert_eq!(out.result, b"\"err\"");
    assert_eq!(out.logs, vec!["kept".to_owned()]);

    let mut host = core_for(&state, &inv);
    host.storage_put(b"k", b"v").unwrap().unwrap();
    host.emit(event()).unwrap().unwrap();
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.diff.len(), 1);
    assert_eq!(out.events.len(), 1);
}

#[test]
fn range_sees_overlay_writes_and_deletes() {
    let state = base(&[(b"a", b"1"), (b"b", b"2"), (b"c", b"3")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    host.storage_put(b"bb", b"9").unwrap().unwrap();
    host.storage_delete(b"c").unwrap().unwrap();

    let cursor = host.range_open(b"a", b"d", false).unwrap();
    let first = host.range_next(cursor, 2).unwrap();
    assert_eq!(
        first,
        vec![
            (b"a".to_vec(), b"1".to_vec()),
            (b"b".to_vec(), b"2".to_vec())
        ]
    );
    let second = host.range_next(cursor, 2).unwrap();
    assert_eq!(second, vec![(b"bb".to_vec(), b"9".to_vec())]);
    assert!(host.range_next(cursor, 2).unwrap().is_empty());

    let back = host.range_open(b"", b"", true).unwrap();
    let keys: Vec<_> = host
        .range_next(back, 10)
        .unwrap()
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    assert_eq!(keys, vec![b"bb".to_vec(), b"b".to_vec(), b"a".to_vec()]);
}

#[test]
fn range_ignores_writes_made_between_batches() {
    let state = base(&[(b"a", b"1"), (b"c", b"3"), (b"e", b"5")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let cursor = host.range_open(b"", b"", false).unwrap();
    assert_eq!(host.range_next(cursor, 1).unwrap().len(), 1);
    host.storage_put(b"b", b"2").unwrap().unwrap();
    host.storage_delete(b"c").unwrap().unwrap();
    let keys: Vec<_> = host
        .range_next(cursor, 10)
        .unwrap()
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    // The cursor reads the state as of its opening.
    assert_eq!(keys, vec![b"c".to_vec(), b"e".to_vec()]);
    assert_eq!(host.storage_get(b"c"), Ok(None));
}

#[test]
fn range_is_lazy() {
    let state: BTreeMap<Vec<u8>, Vec<u8>> = (0u32..100_000)
        .map(|i| (stored_key(GENERATION, &i.to_be_bytes()), b"v".to_vec()))
        .collect();
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let cursor = host.range_open(b"", b"", false).unwrap();
    assert_eq!(host.range_next(cursor, 10).unwrap().len(), 10);
    assert!(host.peak_buffered() <= 10, "{}", host.peak_buffered());
    let big = host.range_next(cursor, 5_000).unwrap();
    assert_eq!(big.len(), 1_000, "max is capped at 1,000");
}

/// 1,000 values of about 1 MiB each made one `range_next` gather
/// about 1 GiB on the host before the guest (64 MiB) saw any of it. A batch now stops at
/// `MAX_RANGE_BATCH_BYTES`, and the next one carries on where it stopped.
#[test]
fn a_range_batch_stops_at_its_byte_cap_and_the_next_carries_on() {
    const VALUE: usize = 1024 * 1024;
    const ENTRIES: u32 = 20;
    let state: BTreeMap<Vec<u8>, Vec<u8>> = (0..ENTRIES)
        .map(|i| (stored_key(GENERATION, &i.to_be_bytes()), vec![b'v'; VALUE]))
        .collect();
    let inv = inv(InvocationKind::View);
    let mut host = core_for(&state, &inv);
    let cursor = host.range_open(b"", b"", false).unwrap();
    let mut seen = Vec::new();
    let mut batches = 0;
    loop {
        let batch = host.range_next(cursor, MAX_RANGE_BATCH).unwrap();
        if batch.is_empty() {
            break;
        }
        batches += 1;
        let bytes: usize = batch.iter().map(|(k, v)| k.len() + v.len()).sum();
        assert!(bytes <= MAX_RANGE_BATCH_BYTES, "a batch of {bytes} bytes");
        seen.extend(batch.into_iter().map(|(k, _)| k));
    }
    let want: Vec<Vec<u8>> = (0..ENTRIES).map(|i| i.to_be_bytes().to_vec()).collect();
    assert_eq!(seen, want, "every entry once, in order");
    assert!(batches > 1, "{batches}");
    assert!(
        host.peak_buffered_bytes() <= MAX_RANGE_BATCH_BYTES + VALUE + 64,
        "{}",
        host.peak_buffered_bytes()
    );
}

/// An entry larger than the cap on its own still comes back, alone, so the cursor moves on.
#[test]
fn an_entry_past_the_byte_cap_comes_back_alone() {
    let big = vec![b'b'; MAX_RANGE_BATCH_BYTES + 1];
    let state: BTreeMap<Vec<u8>, Vec<u8>> = [
        (stored_key(GENERATION, b"a"), big.clone()),
        (stored_key(GENERATION, b"b"), b"small".to_vec()),
    ]
    .into_iter()
    .collect();
    let inv = inv(InvocationKind::View);
    let mut host = core_for(&state, &inv);
    let cursor = host.range_open(b"", b"", false).unwrap();
    let first = host.range_next(cursor, 10).unwrap();
    assert_eq!(first, vec![(b"a".to_vec(), big)]);
    let second = host.range_next(cursor, 10).unwrap();
    assert_eq!(second, vec![(b"b".to_vec(), b"small".to_vec())]);
    assert!(host.range_next(cursor, 10).unwrap().is_empty());
}

#[test]
fn add_counts_as_one_write_and_sums() {
    let state = base(&[(b"k", &cbor(5)), (b"s", b"\x61x")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    host.storage_add(b"k", 3).unwrap().unwrap();
    host.storage_add(b"k", 3).unwrap().unwrap();
    host.storage_add(b"fresh", -2).unwrap().unwrap();
    assert!(matches!(host.storage_add(b"s", 1), Err(HostDenied(_))));
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.usage.writes, 3);
    let diff: BTreeMap<_, _> = out.diff.into_iter().map(|w| (w.key, w.value)).collect();
    assert_eq!(diff[&stored_key(GENERATION, b"k")], Some(cbor(11)));
    assert_eq!(diff[&stored_key(GENERATION, b"fresh")], Some(cbor(-2)));
}

#[test]
fn add_refuses_a_non_shortest_integer() {
    // 5 encoded with a one-byte argument (0x18 0x05) is valid CBOR but not deterministic.
    let state = base(&[(b"k", b"\x18\x05")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    assert!(matches!(host.storage_add(b"k", 1), Err(HostDenied(_))));
}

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
fn stored_keys_carry_the_generation() {
    let mut state = base(&[]);
    state.insert(stored_key(1, b"old"), b"x".to_vec());
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    assert_eq!(host.storage_get(b"old"), Ok(None));
    let all = host.range_open(b"", b"", false).unwrap();
    assert!(host.range_next(all, 10).unwrap().is_empty());
    host.storage_put(b"k", b"v").unwrap().unwrap();
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    let mut expected = 0u64.to_be_bytes().to_vec();
    expected.extend_from_slice(b"k");
    assert_eq!(out.diff[0].key, expected);
    assert_eq!(out.diff[0].value, Some(b"v".to_vec()));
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

/// A logged run starts actions: a call, a timer tick or a delivered xcall, each with its own
/// unique ids. A view, an action, init or a migration does not.
#[test]
fn logged_runs_start_actions_and_others_do_not() {
    let state = base(&[]);
    for kind in [
        InvocationKind::Call,
        InvocationKind::Timer,
        InvocationKind::XcallDeliver,
    ] {
        let run = Invocation {
            timer: (kind == InvocationKind::Timer).then_some(TimerCtx {
                scheduled_ms: 1_000,
                previous_ms: None,
            }),
            ..inv(kind)
        };
        let mut host = core_for(&state, &run);
        assert_eq!(
            host.start_action("enrich", b"{}"),
            Ok(Ok("a.3.42.0".to_owned())),
            "{kind:?}"
        );
    }
    for kind in [
        InvocationKind::View,
        InvocationKind::Action,
        InvocationKind::Init,
        InvocationKind::Migrate,
    ] {
        let mut host = core_for(&state, &inv(kind));
        assert!(
            matches!(host.start_action("enrich", b"{}"), Err(HostDenied(_))),
            "{kind:?}"
        );
    }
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
fn abi_reads_method_attributes() {
    let abi = Abi::from_json(&json!({
        "abiVersion": 1,
        "world": "calimero:app@0.5.13",
        "methods": {
            "init": { "kind": "init", "params": [], "returns": null },
            "book": { "kind": "call", "params": [["roomId", "string"]], "returns": "string" },
            "availability": { "kind": "view" },
            "adminRelease": { "kind": "call", "confirm": true },
            "releaseNoShows": { "kind": "timer", "every": "1m", "allowSystem": true }
        }
    }))
    .unwrap();
    assert_eq!(abi.methods["init"].kind, MethodKind::Init);
    assert_eq!(abi.methods["book"].kind, MethodKind::Call);
    assert_eq!(abi.methods["availability"].kind, MethodKind::View);
    assert!(abi.methods["adminRelease"].confirm);
    let tick = &abi.methods["releaseNoShows"];
    assert_eq!(tick.every, Some(Duration::from_secs(60)));
    assert!(tick.allow_system);

    assert!(
        Abi::from_json(&json!({ "abiVersion": 1, "methods": { "x": { "kind": "timer" } } }))
            .is_err()
    );
    assert!(Abi::from_json(
        &json!({ "abiVersion": 1, "methods": { "x": { "kind": "call", "every": "1m" } } })
    )
    .is_err());
    assert!(Abi::from_json(&json!({ "abiVersion": 1 })).is_err());
}

/// `subscribable` marks a view clients may watch; it is refused on any other kind.
#[test]
fn only_a_view_is_subscribable() {
    let abi = Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "result": { "kind": "view", "subscribable": true },
            "plain": { "kind": "view" }
        }
    }))
    .unwrap();
    assert!(abi.methods["result"].subscribable);
    assert!(!abi.methods["plain"].subscribable);
    for kind in ["call", "init", "action"] {
        let err = Abi::from_json(&json!({
            "abiVersion": 1,
            "methods": { "x": { "kind": kind, "subscribable": true } }
        }))
        .unwrap_err();
        assert!(err.to_string().contains("only for views"), "{kind}: {err}");
    }
}

/// `acceptsBody` marks a call that takes the request's byte body; it is refused on any other kind.
#[test]
fn only_a_call_accepts_a_body() {
    let abi = Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "upload": { "kind": "call", "acceptsBody": true },
            "plain": { "kind": "call" }
        }
    }))
    .unwrap();
    assert!(abi.methods["upload"].accepts_body);
    assert!(!abi.methods["plain"].accepts_body);
    for kind in ["view", "init", "action"] {
        let err = Abi::from_json(&json!({
            "abiVersion": 1,
            "methods": { "x": { "kind": kind, "acceptsBody": true } }
        }))
        .unwrap_err();
        assert!(err.to_string().contains("only for call"), "{kind}: {err}");
    }
}

/// `publicView` marks a view served to anyone; the ABI refuses it on any other kind and beside `confirm`.
#[test]
fn only_a_view_is_public() {
    let abi = Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "shown": { "kind": "view", "publicView": true },
            "plain": { "kind": "view" }
        }
    }))
    .unwrap();
    assert!(abi.methods["shown"].public_view);
    assert!(!abi.methods["plain"].public_view);
    for kind in ["call", "init", "action"] {
        let err = Abi::from_json(&json!({
            "abiVersion": 1,
            "methods": { "x": { "kind": kind, "publicView": true } }
        }))
        .unwrap_err();
        assert!(err.to_string().contains("only for views"), "{kind}: {err}");
    }
    let err = Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": { "x": { "kind": "view", "confirm": true, "publicView": true } }
    }))
    .unwrap_err();
    assert!(err.to_string().contains("`confirm`"), "{err}");
}

/// A `confirm` call's body would be lost across the step-up, so the ABI refuses both flags.
#[test]
fn a_confirm_method_cannot_accept_a_body() {
    let err = Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": { "x": { "kind": "call", "confirm": true, "acceptsBody": true } }
    }))
    .unwrap_err();
    assert!(err.to_string().contains("`confirm`"), "{err}");
}

/// The app sets how often a watch of a view may be sent a new answer, within 250 ms–10 s.
#[test]
fn a_subscribable_view_carries_its_watch_interval() {
    let abi = Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "fast": { "kind": "view", "subscribable": true, "watchIntervalMs": 250 },
            "plain": { "kind": "view", "subscribable": true }
        }
    }))
    .unwrap();
    assert_eq!(
        abi.methods["fast"].watch_interval,
        Some(Duration::from_millis(250))
    );
    assert_eq!(abi.methods["plain"].watch_interval, None);
    for (method, why) in [
        (
            json!({ "kind": "view", "subscribable": true, "watchIntervalMs": 100 }),
            "250 to 10000",
        ),
        (
            json!({ "kind": "view", "subscribable": true, "watchIntervalMs": 20_000 }),
            "250 to 10000",
        ),
        (
            json!({ "kind": "view", "watchIntervalMs": 500 }),
            "only for subscribable",
        ),
    ] {
        let err =
            Abi::from_json(&json!({ "abiVersion": 1, "methods": { "x": method } })).unwrap_err();
        assert!(err.to_string().contains(why), "{err}");
    }
}

/// A recorded view's read set holds the keys it got and the part of each range it scanned:
/// a write past where a cursor stopped does not touch it.
#[test]
fn a_view_records_what_it_read() {
    let state = base(&[(b"a", b"1"), (b"b", b"2"), (b"c", b"3"), (b"x", b"9")]);
    let mut host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    assert_eq!(host.storage_get(b"x"), Ok(Some(b"9".to_vec())));
    let cursor = host.range_open(b"a", b"d", false).unwrap();
    assert_eq!(host.range_next(cursor, 2).unwrap().len(), 2);
    host.range_close(cursor);
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    let set = out.read_set.unwrap();
    assert!(set.unbounded().is_none());
    let touched = |k: &[u8]| set.touches_key(&stored_key(GENERATION, k));
    assert!(touched(b"x"));
    assert!(touched(b"a"));
    assert!(touched(b"b"));
    assert!(touched(b"ab"));
    assert!(!touched(b"c"));
    assert!(!touched(b"y"));

    // Without `with_read_set` nothing is recorded.
    let host = core_for(&state, &inv(InvocationKind::View));
    let _ = host.storage_get(b"x");
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert!(out.read_set.is_none());
}

/// A view's read set names each system fact it read (and only those), the clock, blobs and
/// the caller apart: state reads alone name none of them.
#[test]
fn a_view_records_which_system_facts_it_read() {
    let state = base(&[(b"a", b"1")]);
    let finish = |host: HostCore| {
        host.finish(Status::Ok, Vec::new(), Usage::default())
            .read_set
            .unwrap()
    };
    let host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    let _ = host.storage_get(b"a");
    let set = finish(host);
    assert!(!set.reads_system());
    assert!(!set.reads_clock() && !set.reads_blobs() && !set.reads_caller());

    let host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    let _ = host.org();
    let _ = host.org_role("ada");
    let _ = host.in_team("bob", "t");
    let _ = host.orgs_of("cy");
    let set = finish(host);
    let reads: Vec<_> = set.system_reads().unwrap().iter().cloned().collect();
    assert_eq!(
        reads,
        vec![
            SystemRead::App,
            SystemRead::Role("ada".into()),
            SystemRead::OrgsOf("cy".into()),
            SystemRead::Team {
                account: "bob".into(),
                team: "t".into()
            },
        ]
    );
    assert!(!set.reads_caller());

    let host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    let _ = host.grant_scope();
    let _ = host.wall_ms();
    let set = finish(host);
    assert!(set.reads_caller() && set.reads_clock());
    assert_eq!(
        set.system_reads()
            .unwrap()
            .iter()
            .cloned()
            .collect::<Vec<_>>(),
        vec![SystemRead::Grant("ada".into())]
    );

    // A sealed file's metadata and uploader are the app's blobs, as `blobs_info` is.
    for read in [
        (|h: &HostCore| drop(h.files_info("f"))) as fn(&HostCore),
        |h: &HostCore| drop(h.files_uploader("f")),
    ] {
        let host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
        read(&host);
        assert!(finish(host).reads_blobs());
    }

    // Past the cap the set reads "anything in the system", not a cut-down list.
    let host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    for i in 0..=MAX_SYSTEM_READS {
        let _ = host.org_role(&i.to_string());
    }
    let set = finish(host);
    assert!(set.reads_system());
    assert!(set.system_reads().is_none());
}

/// The log index a view reads at moves with every entry the app applies, as its clock does:
/// a view that read it is re-run on every entry, never left answering an old index.
#[test]
fn a_view_that_reads_the_applied_index_follows_every_entry() {
    let state = base(&[(b"a", b"1")]);
    let host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    let _ = host.applied_index();
    let set = host
        .finish(Status::Ok, Vec::new(), Usage::default())
        .read_set
        .unwrap();
    assert!(set.reads_clock());
}

/// A cursor read to its end covers its whole range, even when the view never closed it.
#[test]
fn an_exhausted_cursor_covers_its_range() {
    let state = base(&[(b"a", b"1")]);
    let mut host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    let cursor = host.range_open(b"a", b"d", false).unwrap();
    assert_eq!(host.range_next(cursor, 10).unwrap().len(), 1);
    assert!(host.range_next(cursor, 10).unwrap().is_empty());
    let set = host
        .finish(Status::Ok, Vec::new(), Usage::default())
        .read_set
        .unwrap();
    assert!(set.touches_key(&stored_key(GENERATION, b"c")));
    assert!(!set.touches_key(&stored_key(GENERATION, b"d")));
}

/// A reverse cursor closed early covers from the last key it returned to its end; an
/// empty range read to its end covers the whole range, so the first key written into it
/// touches the view; a range's end is never in it.
#[test]
fn reverse_and_empty_scans_cover_what_the_view_saw() {
    let state = base(&[(b"a", b"1"), (b"b", b"2"), (b"c", b"3")]);
    let touched =
        |set: &calimero_app_host::ReadSet, k: &[u8]| set.touches_key(&stored_key(GENERATION, k));

    let mut host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    let cursor = host.range_open(b"a", b"d", true).unwrap();
    let batch = host.range_next(cursor, 2).unwrap();
    assert_eq!(batch[1].0, b"b".to_vec());
    host.range_close(cursor);
    let set = host
        .finish(Status::Ok, Vec::new(), Usage::default())
        .read_set
        .unwrap();
    assert!(touched(&set, b"b") && touched(&set, b"bz") && touched(&set, b"cz"));
    assert!(!touched(&set, b"a") && !touched(&set, b"az") && !touched(&set, b"d"));

    let mut host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    let cursor = host.range_open(b"m", b"p", false).unwrap();
    assert!(host.range_next(cursor, 10).unwrap().is_empty());
    host.range_close(cursor);
    let set = host
        .finish(Status::Ok, Vec::new(), Usage::default())
        .read_set
        .unwrap();
    assert!(touched(&set, b"m") && touched(&set, b"o"));
    assert!(!touched(&set, b"l") && !touched(&set, b"p"));

    // A cursor opened and dropped without a batch read nothing.
    let mut host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    let cursor = host.range_open(b"a", b"d", false).unwrap();
    assert!(host.range_next(cursor, 0).unwrap().is_empty());
    host.range_close(cursor);
    let set = host
        .finish(Status::Ok, Vec::new(), Usage::default())
        .read_set
        .unwrap();
    assert!(set.ranges().is_empty());
}

/// Past a cap mid-run the set gives up for good: later reads do not make it bounded again,
/// and reading another app's view gives up too.
#[test]
fn a_read_set_that_gives_up_stays_unbounded() {
    let state = base(&[(b"a", b"1")]);
    let host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    for i in 0..=calimero_app_host::MAX_READ_SET_KEYS as u32 {
        let _ = host.storage_get(&i.to_be_bytes());
    }
    let _ = host.storage_get(b"a");
    let set = host
        .finish(Status::Ok, Vec::new(), Usage::default())
        .read_set
        .unwrap();
    assert!(set.unbounded().is_some());
    assert!(set.keys().is_empty());
}

#[test]
fn an_action_declares_its_wall_clock_and_defaults_to_ten_seconds() {
    let abi = Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "plain": { "kind": "action" },
            "long": { "kind": "action", "action": { "wallSecs": 120 } },
            "most": { "kind": "action", "action": { "wallSecs": MAX_ACTION_WALL_SECS } }
        }
    }))
    .unwrap();
    let wall = |name: &str| match abi.methods[name].kind {
        MethodKind::Action { wall_secs } => wall_secs,
        ref other => panic!("{name} is {other:?}"),
    };
    assert_eq!(wall("plain"), DEFAULT_ACTION_WALL_SECS);
    assert_eq!(wall("long"), 120);
    assert_eq!(wall("most"), 300);
    assert_eq!(
        Budget::action(120).wall_clock,
        Duration::from_secs(120),
        "fuel and memory stay a call's"
    );
    assert_eq!(Budget::action(120).fuel, Budget::call().fuel);

    for action in [
        json!({ "wallSecs": 0 }),
        json!({ "wallSecs": MAX_ACTION_WALL_SECS + 1 }),
        json!({ "wallSecs": "60" }),
        json!({}),
        json!(60),
    ] {
        let bad =
            json!({ "abiVersion": 1, "methods": { "x": { "kind": "action", "action": action } } });
        assert!(
            matches!(Abi::from_json(&bad), Err(PrepareError::BadAbi(_))),
            "{bad}"
        );
    }
    let on_a_call = json!({ "abiVersion": 1, "methods": { "x": { "kind": "call", "action": { "wallSecs": 60 } } } });
    assert!(matches!(
        Abi::from_json(&on_a_call),
        Err(PrepareError::BadAbi(_))
    ));
}

#[test]
fn abi_ignores_unknown_keys_and_refuses_bad_known_ones() {
    let abi = Abi::from_json(&json!({
        "abiVersion": 1,
        "futureTopLevel": { "anything": true },
        "methods": { "x": { "kind": "call", "futureAttribute": 7 } }
    }))
    .unwrap();
    assert_eq!(abi.methods["x"].kind, MethodKind::Call);

    for bad in [
        json!({ "abiVersion": 1, "methods": { "x": { "kind": "call", "confirm": "yes" } } }),
        json!({ "abiVersion": 1, "methods": { "x": { "kind": 3 } } }),
        json!({ "abiVersion": 1, "methods": [] }),
        json!({ "abiVersion": "1", "methods": {} }),
        json!({ "abiVersion": 0, "methods": {} }),
        json!({ "abiVersion": 1, "methods": { "t": { "kind": "timer", "every": 5 } } }),
        json!({ "abiVersion": 1, "methods": { "x": { "kind": "migrate" } } }),
        json!({ "abiVersion": 1, "methods": { "x": { "kind": "action", "allowAction": 1 } } }),
    ] {
        assert!(
            matches!(Abi::from_json(&bad), Err(PrepareError::BadAbi(_))),
            "{bad}"
        );
    }
}

#[test]
fn abi_version_is_required_and_checked() {
    assert_eq!(SUPPORTED_ABI_VERSIONS, &[1]);
    assert!(Abi::from_json(&json!({ "abiVersion": 1, "methods": {} })).is_ok());
    assert!(matches!(
        Abi::from_json(&json!({ "abiVersion": 2, "methods": {} })),
        Err(PrepareError::UnsupportedAbiVersion(2))
    ));
    assert!(matches!(
        Abi::from_json(&json!({ "methods": {} })),
        Err(PrepareError::MissingAbiVersion)
    ));
}

fn keys(batch: Vec<KeyValue>) -> Vec<Vec<u8>> {
    batch.into_iter().map(|(k, _)| k).collect()
}

fn assert_send_static<T: Send + 'static>() {}

#[test]
fn host_core_is_send_and_static() {
    // wasmtime needs `Store<T: 'static>` and `Send` store data for wasi and async calls.
    assert_send_static::<HostCore>();
}

#[test]
fn timer_slot_must_match_the_kind() {
    let state = Arc::new(base(&[]));
    let dir = Arc::new(NoDirectory);
    let tick = inv(InvocationKind::Timer);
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
fn reverse_range_ignores_writes_between_batches() {
    let state = base(&[(b"a", b"a"), (b"c", b"c"), (b"e", b"e"), (b"g", b"g")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let cursor = host.range_open(b"", b"", true).unwrap();
    assert_eq!(
        keys(host.range_next(cursor, 1).unwrap()),
        vec![b"g".to_vec()]
    );
    host.storage_delete(b"e").unwrap().unwrap();
    host.storage_put(b"f", b"F").unwrap().unwrap();
    host.storage_put(b"d", b"D").unwrap().unwrap();
    host.storage_put(b"h", b"H").unwrap().unwrap();
    assert_eq!(
        keys(host.range_next(cursor, 2).unwrap()),
        vec![b"e".to_vec(), b"c".to_vec()]
    );
    host.storage_put(b"a", b"A2").unwrap().unwrap();
    assert_eq!(
        host.range_next(cursor, 10).unwrap(),
        vec![(b"a".to_vec(), b"a".to_vec())]
    );
}

#[test]
fn forward_range_keeps_a_key_deleted_after_opening() {
    let state = base(&[(b"a", b"a"), (b"b", b"b"), (b"c", b"c")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let cursor = host.range_open(b"", b"", false).unwrap();
    assert_eq!(
        keys(host.range_next(cursor, 1).unwrap()),
        vec![b"a".to_vec()]
    );
    host.storage_delete(b"b").unwrap().unwrap();
    assert_eq!(
        keys(host.range_next(cursor, 1).unwrap()),
        vec![b"b".to_vec()]
    );
    assert_eq!(
        keys(host.range_next(cursor, 1).unwrap()),
        vec![b"c".to_vec()]
    );
    assert!(host.range_next(cursor, 1).unwrap().is_empty());
}

#[test]
fn tombstones_empty_ranges_and_max_zero() {
    let state = base(&[(b"a", b"a"), (b"b", b"b"), (b"c", b"c"), (b"d", b"d")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    for key in [b"a", b"b", b"c"] {
        host.storage_delete(key).unwrap().unwrap();
    }
    let cursor = host.range_open(b"", b"", false).unwrap();
    assert!(host.range_next(cursor, 0).unwrap().is_empty());
    assert_eq!(
        keys(host.range_next(cursor, 1).unwrap()),
        vec![b"d".to_vec()]
    );
    let inverted = host.range_open(b"z", b"a", false).unwrap();
    assert!(host.range_next(inverted, 10).unwrap().is_empty());
    let empty = host.range_open(b"a", b"a", true).unwrap();
    assert!(host.range_next(empty, 10).unwrap().is_empty());
}

#[test]
fn range_stops_at_the_next_generation() {
    let mut state = base(&[(b"\xff\xff\xff\xff\xff\xff\xff\xff\xff", b"v")]);
    state.insert(stored_key(1, b""), b"g1".to_vec());
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let forward = host.range_open(b"", b"", false).unwrap();
    assert_eq!(host.range_next(forward, 10).unwrap().len(), 1);
    let reverse = host.range_open(b"", b"", true).unwrap();
    assert_eq!(host.range_next(reverse, 10).unwrap().len(), 1);
}

/// The RFC 8949 shortest encoding of `n`, written out by hand as the reference.
fn shortest(n: i128) -> Vec<u8> {
    let (major, magnitude) = if n >= 0 {
        (0u8, u64::try_from(n).unwrap())
    } else {
        (1u8, u64::try_from(-1 - n).unwrap())
    };
    let m = major << 5;
    let mut out = Vec::new();
    if magnitude < 24 {
        out.push(m | u8::try_from(magnitude).unwrap());
    } else if let Ok(b) = u8::try_from(magnitude) {
        out.extend([m | 24, b]);
    } else if let Ok(h) = u16::try_from(magnitude) {
        out.push(m | 25);
        out.extend(h.to_be_bytes());
    } else if let Ok(w) = u32::try_from(magnitude) {
        out.push(m | 26);
        out.extend(w.to_be_bytes());
    } else {
        out.push(m | 27);
        out.extend(magnitude.to_be_bytes());
    }
    out
}

fn added(start: Option<Vec<u8>>, delta: i64) -> Result<Vec<u8>, HostDenied> {
    let state = match start {
        Some(value) => base(&[(b"k", &value)]),
        None => base(&[]),
    };
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    host.storage_add(b"k", delta)?
        .expect("under the run's limits");
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    Ok(out.diff[0].value.clone().unwrap())
}

#[test]
fn add_writes_the_shortest_encoding() {
    for delta in [
        0,
        23,
        24,
        255,
        256,
        65_535,
        65_536,
        i64::MAX,
        -1,
        -24,
        -25,
        -256,
        -257,
        i64::MIN,
    ] {
        assert_eq!(
            added(None, delta).unwrap(),
            shortest(i128::from(delta)),
            "{delta}"
        );
    }
    let near_max = shortest(i128::from(u64::MAX) - 5);
    assert_eq!(
        added(Some(near_max), 5).unwrap(),
        shortest(i128::from(u64::MAX))
    );
}

#[test]
fn add_refuses_overflow_and_non_integers() {
    assert!(
        added(Some(shortest(i128::from(u64::MAX))), 1).is_err(),
        "past u64::MAX"
    );
    let most_negative = -1 - i128::from(u64::MAX);
    assert!(
        added(Some(shortest(most_negative)), -1).is_err(),
        "past -2^64"
    );
    assert!(
        added(Some(vec![0xc2, 0x41, 0x05]), 1).is_err(),
        "bignum tag"
    );
    assert!(added(Some(vec![0x05, 0x00]), 1).is_err(), "trailing bytes");
}

/// The index key of record `id` at position `pos`: `"i" ‖ pos (u32 BE)`; the value is `id`.
fn index_key(pos: u32) -> Vec<u8> {
    let mut key = b"i".to_vec();
    key.extend(pos.to_be_bytes());
    key
}

fn position(key: &[u8]) -> u32 {
    u32::from_be_bytes(key[1..5].try_into().unwrap())
}

/// Scans the index in batches of 7, moving every yielded record by `shift` positions (an
/// update that moves its index key) and returns how often each record id was yielded.
fn scan_and_move(host: &mut HostCore, reverse: bool, shift: i64) -> BTreeMap<Vec<u8>, u32> {
    let cursor = host.range_open(b"i", b"j", reverse).unwrap();
    let mut seen = BTreeMap::new();
    for _ in 0..1_000 {
        let batch = host.range_next(cursor, 7).unwrap();
        if batch.is_empty() {
            return seen;
        }
        for (key, id) in batch {
            *seen.entry(id.clone()).or_insert(0) += 1;
            let moved = u32::try_from(i64::from(position(&key)) + shift).unwrap();
            host.storage_delete(&key).unwrap().unwrap();
            host.storage_put(&index_key(moved), &id).unwrap().unwrap();
        }
    }
    panic!("the scan did not end");
}

fn index(positions: std::ops::Range<u32>) -> BTreeMap<Vec<u8>, Vec<u8>> {
    positions
        .map(|pos| {
            (
                stored_key(GENERATION, &index_key(pos)),
                pos.to_be_bytes().to_vec(),
            )
        })
        .collect()
}

#[test]
fn scan_does_not_see_its_own_forward_moves() {
    let state = index(0..50);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let seen = scan_and_move(&mut host, false, 1_000);
    assert_eq!(seen.len(), 50);
    assert!(seen.values().all(|&n| n == 1), "{seen:?}");
}

#[test]
fn reverse_scan_does_not_see_its_own_backward_moves() {
    let state = index(1_000..1_050);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let seen = scan_and_move(&mut host, true, -1_000);
    assert_eq!(seen.len(), 50);
    assert!(seen.values().all(|&n| n == 1), "{seen:?}");
}

#[test]
fn reads_after_a_scan_see_its_writes() {
    let state = index(0..50);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let _ = scan_and_move(&mut host, false, 1_000);
    assert_eq!(host.storage_get(&index_key(0)), Ok(None));
    assert_eq!(
        host.storage_get(&index_key(1_000)),
        Ok(Some(0u32.to_be_bytes().to_vec()))
    );
    let after = host.range_open(b"i", b"j", false).unwrap();
    let positions: Vec<u32> = keys(host.range_next(after, 100).unwrap())
        .iter()
        .map(|key| position(key))
        .collect();
    assert_eq!(positions, (1_000..1_050).collect::<Vec<_>>());
}

#[test]
fn a_cursor_sees_writes_made_before_it_opened() {
    let state = base(&[(b"b", b"1")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    host.storage_put(b"a", b"0").unwrap().unwrap();
    host.storage_delete(b"b").unwrap().unwrap();
    let cursor = host.range_open(b"", b"", false).unwrap();
    host.storage_put(b"c", b"2").unwrap().unwrap();
    host.storage_put(b"a", b"9").unwrap().unwrap();
    assert_eq!(
        host.range_next(cursor, 10).unwrap(),
        vec![(b"a".to_vec(), b"0".to_vec())]
    );
}

struct OrgDirectory;

impl Directory for OrgDirectory {
    fn org(&self) -> Option<String> {
        Some("acme".to_owned())
    }
    fn app_owner(&self) -> String {
        "owner".to_owned()
    }
    fn org_role(&self, _account: &str) -> Option<OrgRole> {
        None
    }
    fn in_team(&self, _account: &str, _team: &str) -> bool {
        false
    }
    fn team_exists(&self, team: &str) -> bool {
        team == "ops"
    }
    fn orgs_of(&self, _account: &str) -> Vec<(String, OrgRole)> {
        Vec::new()
    }
}

fn org_core() -> HostCore {
    HostCore::new(
        "app",
        Arc::new(base(&[])),
        0,
        inv(InvocationKind::Call),
        Arc::new(OrgDirectory),
    )
    .unwrap()
}

fn emitted(audience: Audience) -> Result<(), String> {
    let mut host = org_core();
    let result = host
        .emit(Event {
            name: "e".to_owned(),
            data: Vec::new(),
            audience,
        })
        .unwrap();
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(
        out.events.len(),
        usize::from(result.is_ok()),
        "a refused event is not recorded"
    );
    result
}

#[test]
fn emit_checks_the_audience() {
    let refused = |reason: &str| Err(reason.to_owned());
    assert_eq!(emitted(Audience::All), Ok(()));
    assert_eq!(emitted(Audience::Caller), Ok(()));
    assert_eq!(emitted(Audience::Accounts(vec!["ada".to_owned()])), Ok(()));
    assert_eq!(emitted(Audience::Team("ops".to_owned())), Ok(()));
    assert_eq!(emitted(Audience::OrgMembers("acme".to_owned())), Ok(()));
    assert_eq!(emitted(Audience::OrgAdmins("acme".to_owned())), Ok(()));

    assert_eq!(
        emitted(Audience::Accounts(Vec::new())),
        refused(EMIT_BAD_AUDIENCE)
    );
    assert_eq!(
        emitted(Audience::Accounts(vec![String::new()])),
        refused(EMIT_BAD_AUDIENCE)
    );
    assert_eq!(
        emitted(Audience::Team(String::new())),
        refused(EMIT_BAD_AUDIENCE)
    );
    assert_eq!(
        emitted(Audience::OrgMembers(String::new())),
        refused(EMIT_BAD_AUDIENCE)
    );
    assert_eq!(
        emitted(Audience::OrgAdmins(String::new())),
        refused(EMIT_BAD_AUDIENCE)
    );
    assert_eq!(
        emitted(Audience::Team("devs".to_owned())),
        refused(EMIT_UNKNOWN_TEAM)
    );
    assert_eq!(
        emitted(Audience::OrgMembers("other".to_owned())),
        refused(EMIT_FOREIGN_ORG)
    );
    assert_eq!(
        emitted(Audience::OrgAdmins("other".to_owned())),
        refused(EMIT_FOREIGN_ORG)
    );
}

#[test]
fn emit_bounds_names_data_and_count() {
    let mut host = org_core();
    let sized = |name: usize, data: usize| Event {
        name: "n".repeat(name),
        data: vec![0; data],
        audience: Audience::All,
    };
    assert_eq!(host.emit(sized(MAX_EVENT_NAME_BYTES, 0)), Ok(Ok(())));
    assert_eq!(
        host.emit(sized(MAX_EVENT_NAME_BYTES + 1, 0)),
        Ok(Err(EMIT_NAME_TOO_LONG.to_owned()))
    );
    assert_eq!(host.emit(sized(1, MAX_EVENT_DATA_BYTES)), Ok(Ok(())));
    assert_eq!(
        host.emit(sized(1, MAX_EVENT_DATA_BYTES + 1)),
        Ok(Err(EMIT_DATA_TOO_LARGE.to_owned()))
    );
    for _ in 2..MAX_EVENTS {
        assert_eq!(host.emit(sized(1, 0)), Ok(Ok(())));
    }
    assert_eq!(MAX_EVENTS, 1_000);
    assert_eq!(
        host.emit(sized(1, 0)),
        Ok(Err(EMIT_TOO_MANY.to_owned())),
        "the 1,001st event"
    );
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.events.len(), MAX_EVENTS);
}

#[test]
fn cursor_sees_value_as_of_open_after_overwrite() {
    let state = base(&[]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    host.storage_put(b"k", b"1").unwrap().unwrap();
    let cursor = host.range_open(b"", b"", false).unwrap();
    host.storage_put(b"k", b"2").unwrap().unwrap();
    assert_eq!(
        host.range_next(cursor, 10).unwrap(),
        vec![(b"k".to_vec(), b"1".to_vec())]
    );
    assert_eq!(host.storage_get(b"k"), Ok(Some(b"2".to_vec())));
}

#[test]
fn cursor_sees_key_as_of_open_after_delete() {
    let state = base(&[]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    host.storage_put(b"k", b"1").unwrap().unwrap();
    let cursor = host.range_open(b"", b"", false).unwrap();
    host.storage_delete(b"k").unwrap().unwrap();
    assert_eq!(
        host.range_next(cursor, 10).unwrap(),
        vec![(b"k".to_vec(), b"1".to_vec())]
    );
    assert_eq!(host.storage_get(b"k"), Ok(None));
}

#[test]
fn cursor_sees_committed_value_overwritten_after_open() {
    let state = base(&[(b"k", b"committed")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let cursor = host.range_open(b"", b"", false).unwrap();
    host.storage_put(b"k", b"new").unwrap().unwrap();
    host.storage_put(b"k", b"newer").unwrap().unwrap();
    assert_eq!(
        host.range_next(cursor, 10).unwrap(),
        vec![(b"k".to_vec(), b"committed".to_vec())]
    );
}

fn ids(id_term: u64, id_seq: u64) -> Vec<String> {
    let state = base(&[(b"k", b"v")]);
    let mut inv = inv(InvocationKind::Call);
    inv.id_term = id_term;
    inv.id_seq = id_seq;
    let mut host = core_for(&state, &inv);
    (0..3).map(|_| host.unique_id().unwrap()).collect()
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

#[test]
fn keys_are_capped_at_one_kib() {
    let state = base(&[]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let fits = vec![b'k'; MAX_KEY_BYTES];
    let over = vec![b'k'; MAX_KEY_BYTES + 1];
    assert_eq!(MAX_KEY_BYTES, 1_024);
    assert_eq!(host.storage_put(&fits, b"v"), Ok(Ok(())));
    assert_eq!(host.storage_get(&fits), Ok(Some(b"v".to_vec())));
    assert!(matches!(host.storage_put(&over, b"v"), Err(HostDenied(_))));
    assert!(matches!(host.storage_get(&over), Err(HostDenied(_))));
    assert!(matches!(host.storage_delete(&over), Err(HostDenied(_))));
    assert!(matches!(host.storage_add(&over, 1), Err(HostDenied(_))));
    assert!(matches!(
        host.range_open(&over, b"", false),
        Err(HostDenied(_))
    ));
    assert!(matches!(
        host.range_open(b"", &over, false),
        Err(HostDenied(_))
    ));
}

/// Drains a cursor one entry at a time.
fn drain_one_by_one(host: &mut HostCore, reverse: bool) -> Vec<KeyValue> {
    let cursor = host.range_open(b"", b"", reverse).unwrap();
    let mut all = Vec::new();
    loop {
        let batch = host.range_next(cursor, 1).unwrap();
        assert!(batch.len() <= 1);
        let Some(entry) = batch.into_iter().next() else {
            return all;
        };
        all.push(entry);
    }
}

#[test]
fn single_entry_batches_merge_puts_and_tombstones() {
    let state = base(&[(b"b", b"B"), (b"d", b"D"), (b"f", b"F"), (b"h", b"H")]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    host.storage_put(b"a", b"a").unwrap().unwrap(); // before every committed key
    host.storage_delete(b"d").unwrap().unwrap(); // hides a committed key
    host.storage_put(b"e", b"e").unwrap().unwrap(); // between committed keys
    host.storage_put(b"f", b"F2").unwrap().unwrap(); // overwrites a committed key
    host.storage_delete(b"g").unwrap().unwrap(); // tombstone with no committed key
    host.storage_put(b"z", b"z").unwrap().unwrap(); // after every committed key
    let expected: Vec<KeyValue> = [
        (b"a", &b"a"[..]),
        (b"b", b"B"),
        (b"e", b"e"),
        (b"f", b"F2"),
        (b"h", b"H"),
        (b"z", b"z"),
    ]
    .iter()
    .map(|(k, v)| (k.to_vec(), v.to_vec()))
    .collect();
    assert_eq!(drain_one_by_one(&mut host, false), expected);
    let mut reversed = expected;
    reversed.reverse();
    assert_eq!(drain_one_by_one(&mut host, true), reversed);
}

/// One blob, `[9; 32]`, granted as `"<hex>@<expires_ms>"`.
struct OneBlob;

impl BlobHost for OneBlob {
    fn info(&self, id: &[u8; 32]) -> Option<BlobInfo> {
        (*id == [9; 32]).then(|| BlobInfo {
            size: 3,
            sha256: vec![9; 32],
            mime: "text/plain".to_owned(),
        })
    }
    fn grant(&self, _id: &[u8; 32], expires_ms: u64) -> String {
        format!("grant@{expires_ms}")
    }
}

fn blob_ref(id: [u8; 32]) -> Vec<u8> {
    calimero_cbor::to_vec(&calimero_cbor::Value::Tag(
        BLOB_REF_TAG,
        Box::new(calimero_cbor::Value::Bytes(id.to_vec())),
    ))
    .unwrap()
}

#[test]
fn blobs_answer_from_the_nodes_record_and_grants_expire_from_the_run_clock() {
    let state = base(&[]);
    for kind in [
        InvocationKind::Call,
        InvocationKind::View,
        InvocationKind::Timer,
    ] {
        let mut i = inv(kind);
        if kind == InvocationKind::Timer {
            i.timer = Some(TimerCtx {
                scheduled_ms: 1_000,
                previous_ms: None,
            });
        }
        let mut host = core_for(&state, &i).with_blobs(Arc::new(OneBlob));
        let id = "09".repeat(32);
        assert_eq!(host.blobs_info(&id).unwrap().unwrap().size, 3);
        assert_eq!(host.blobs_info(&"08".repeat(32)), Ok(None));
        assert_eq!(host.blobs_info("not hex"), Ok(None));
        assert_eq!(host.blobs_grant(&id, 60).unwrap(), "grant@61000");
        assert!(host.blobs_grant(&id, 0).is_err());
        assert!(host.blobs_grant(&id, MAX_GRANT_TTL_SECS + 1).is_err());
        assert!(host.blobs_grant(&"08".repeat(32), 60).is_err());
    }
    for kind in [InvocationKind::Action, InvocationKind::Migrate] {
        let host = core_for(&state, &inv(kind)).with_blobs(Arc::new(OneBlob));
        assert!(host.blobs_info(&"09".repeat(32)).is_err(), "{kind:?}");
    }
}

/// [`OneBlob`], published: its grants are minted only where the log records the caller.
struct PublishedBlob;

impl BlobHost for PublishedBlob {
    fn info(&self, id: &[u8; 32]) -> Option<BlobInfo> {
        OneBlob.info(id)
    }
    fn grant(&self, id: &[u8; 32], expires_ms: u64) -> String {
        OneBlob.grant(id, expires_ms)
    }
    fn published(&self, _id: &[u8; 32]) -> bool {
        true
    }
}

#[test]
fn a_published_blob_is_granted_only_in_logged_writes() {
    let state = base(&[]);
    let id = "09".repeat(32);
    for kind in [
        InvocationKind::Call,
        InvocationKind::Init,
        InvocationKind::XcallDeliver,
    ] {
        let mut host = core_for(&state, &inv(kind)).with_blobs(Arc::new(PublishedBlob));
        assert!(host.blobs_grant(&id, 60).is_ok(), "{kind:?}");
    }
    for kind in [InvocationKind::View, InvocationKind::Action] {
        let mut host = core_for(&state, &inv(kind)).with_blobs(Arc::new(PublishedBlob));
        assert!(host.blobs_grant(&id, 60).is_err(), "{kind:?}");
    }
}

#[test]
fn a_value_may_refer_only_to_the_apps_own_blobs() {
    let state = base(&[]);
    let mut host = core_for(&state, &inv(InvocationKind::Call)).with_blobs(Arc::new(OneBlob));
    host.storage_put(b"held", &blob_ref([9; 32]))
        .unwrap()
        .unwrap();
    assert!(matches!(
        host.storage_put(b"other", &blob_ref([8; 32])),
        Err(HostDenied(_))
    ));
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.diff.len(), 1);
}

/// Answers every query with one hit on key `k`.
struct OneHit;

impl SearchHost for OneHit {
    fn query(&self, _q: &SearchQuery) -> Result<SearchPage, String> {
        Ok(SearchPage {
            hits: vec![calimero_app_host::SearchHit {
                key: b"k".to_vec(),
                score: 1.0,
                snippet: String::new(),
            }],
            next: None,
            total: 1,
        })
    }
}

fn query(limit: u32, text: &str) -> SearchQuery {
    SearchQuery {
        table: "notes".into(),
        text: text.into(),
        mode: SearchMode::Words,
        cursor: 0,
        limit,
    }
}

#[test]
fn only_views_search_and_queries_are_bounded() {
    let state = base(&[]);
    let mut view = core_for(&state, &inv(InvocationKind::View)).with_search(Arc::new(OneHit));
    assert_eq!(
        view.search_query(&query(10, "eggs"))
            .unwrap()
            .unwrap()
            .total,
        1
    );
    assert!(view.search_query(&query(0, "eggs")).unwrap().is_err());
    assert!(view
        .search_query(&query(MAX_SEARCH_LIMIT + 1, "eggs"))
        .unwrap()
        .is_err());
    assert!(view
        .search_query(&query(10, &"x".repeat(257)))
        .unwrap()
        .is_err());
    for kind in [
        InvocationKind::Call,
        InvocationKind::Init,
        InvocationKind::Action,
    ] {
        let mut host = core_for(&state, &inv(kind)).with_search(Arc::new(OneHit));
        assert!(host.search_query(&query(10, "eggs")).is_err(), "{kind:?}");
    }
    // Without the node's index no table is searchable.
    let mut bare = core_for(&state, &inv(InvocationKind::View));
    assert!(bare.search_query(&query(10, "eggs")).unwrap().is_err());
}

/// A request makes at most `MAX_SEARCHES_PER_RUN` searches, across its run and the views
/// its xcalls reach, and each one owes fuel for the documents it matched and the hits it
/// returned.
#[test]
fn searches_are_capped_per_run_and_owe_fuel() {
    let state = base(&[]);
    let mut view = core_for(&state, &inv(InvocationKind::View)).with_search(Arc::new(OneHit));
    for _ in 0..calimero_app_host::MAX_SEARCHES_PER_RUN {
        assert!(view.search_query(&query(10, "eggs")).unwrap().is_ok());
    }
    assert_eq!(
        view.search_query(&query(10, "eggs")).unwrap(),
        Err(calimero_app_host::SEARCH_TOO_MANY.to_owned())
    );
    let owed = view.take_host_fuel();
    assert!(
        owed >= u64::from(calimero_app_host::MAX_SEARCHES_PER_RUN)
            * (calimero_app_host::FUEL_SEARCH_QUERY + calimero_app_host::FUEL_PER_SEARCH_HIT),
        "{owed}"
    );
    assert_eq!(view.take_host_fuel(), 0, "taken once");

    // Another run of the same request (a view its xcall reached) shares the count: none left.
    let mut target = core_for(&state, &inv(InvocationKind::View))
        .with_search(Arc::new(OneHit))
        .with_search_budget(view.search_budget());
    assert_eq!(
        target.search_query(&query(10, "eggs")).unwrap(),
        Err(calimero_app_host::SEARCH_TOO_MANY.to_owned())
    );
    // A fresh request has its own.
    let mut fresh = core_for(&state, &inv(InvocationKind::View)).with_search(Arc::new(OneHit));
    assert!(fresh.search_query(&query(10, "eggs")).unwrap().is_ok());
}

/// What a state call owes the host core is the table's: a state access and a fuel per byte
/// of the key and the value (the engine takes `FUEL_HOST_CALL` itself).
#[test]
fn a_read_owes_what_the_fuel_table_says() {
    let value = vec![1u8; 64 << 10];
    let state = base(&[(b"big", &value)]);
    let host = core_for(&state, &inv(InvocationKind::View));
    assert_eq!(host.storage_get(b"big"), Ok(Some(value.clone())));
    let mut host = host;
    assert_eq!(
        host.take_host_fuel(),
        calimero_app_host::FUEL_STATE_ACCESS
            + (3 + value.len()) as u64 * calimero_app_host::FUEL_PER_BYTE
    );
}

/// A host call owes for the bytes it was handed before it
/// checks anything, so a refused or denied call costs fuel too; a denial is still
/// `HostDenied`.
#[test]
fn refused_and_denied_calls_owe_for_the_bytes_they_were_handed() {
    let state = base(&[]);
    let mut view = core_for(&state, &inv(InvocationKind::View)).with_search(Arc::new(OneHit));
    let long = "x".repeat(4_096);
    assert!(view.search_query(&query(10, &long)).unwrap().is_err());
    let owed = view.take_host_fuel();
    assert!(owed >= 4_096, "a refused 4 KiB query owes {owed}");
    assert!(view.search_query(&query(0, "eggs")).unwrap().is_err());
    let owed = view.take_host_fuel();
    assert!(owed >= 4, "a refused limit owes {owed}");

    let mut call = core_for(&state, &inv(InvocationKind::Call));
    let big = vec![0u8; 1 << 20];
    assert!(call.xcall_call("other", "m", &big).unwrap().is_err());
    let owed = call.take_host_fuel();
    assert!(owed >= 1 << 20, "refused 1 MiB xcall arguments owe {owed}");

    let mut call = core_for(&state, &inv(InvocationKind::Call)).with_search(Arc::new(OneHit));
    assert!(matches!(
        call.search_query(&query(10, &long)),
        Err(HostDenied(_))
    ));
    let owed = call.take_host_fuel();
    assert!(owed >= 4_096, "a denied 4 KiB query owes {owed}");
}

/// A write refused with a run limit (`put-checked`, `delete-checked`,
/// `add-checked`) is a soft error, and still owes for the bytes it was handed.
#[test]
fn writes_refused_with_a_run_limit_owe_for_the_bytes_they_were_handed() {
    let state = base(&[]);
    let per_byte = calimero_app_host::FUEL_PER_BYTE;

    let mut call = core_for(&state, &inv(InvocationKind::Call));
    let big = vec![0u8; MAX_RUN_BYTES + 1];
    assert!(matches!(call.storage_put(b"k", &big), Ok(Err(_))));
    assert_eq!(call.take_host_fuel(), (1 + big.len()) as u64 * per_byte);

    let mut call = core_for(&state, &inv(InvocationKind::Call));
    for i in 0..MAX_WRITES {
        call.storage_put(&i.to_be_bytes(), b"v").unwrap().unwrap();
    }
    call.take_host_fuel();
    let key = vec![7u8; 1_000];
    assert!(matches!(call.storage_put(&key, b"value"), Ok(Err(_))));
    assert_eq!(call.take_host_fuel(), (key.len() + 5) as u64 * per_byte);
    assert!(matches!(call.storage_delete(&key), Ok(Err(_))));
    assert_eq!(call.take_host_fuel(), key.len() as u64 * per_byte);
    assert!(matches!(call.storage_add(&key, 1), Ok(Err(_))));
    assert_eq!(call.take_host_fuel(), key.len() as u64 * per_byte);
}

#[test]
fn the_abi_reads_search_fields_and_skips_empty_tables() {
    let abi = Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {},
        "state": { "search": { "notes": ["title"], "rows": [] } },
    }))
    .unwrap();
    assert_eq!(abi.search.len(), 1);
    assert_eq!(abi.search["notes"], vec!["title".to_owned()]);
    assert!(Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {},
        "state": { "search": { "notes": [1] } },
    }))
    .is_err());
}

#[test]
fn xcalls_wait_in_the_outbox_and_go_only_with_an_ok_run() {
    let state = base(&[]);
    let mut host = core_for(&state, &inv(InvocationKind::Call));
    assert_eq!(host.xcall_send("other", "deliver", b"{}"), Ok(Ok(())));
    assert_eq!(
        host.xcall_send("other", "__blob", b"{}"),
        Ok(Err(XCALL_BAD_TARGET.to_owned()))
    );
    assert_eq!(
        host.xcall_send("", "m", b"{}"),
        Ok(Err(XCALL_BAD_TARGET.to_owned()))
    );
    for _ in 1..MAX_XCALLS {
        host.xcall_send("other", "m", b"{}").unwrap().unwrap();
    }
    assert_eq!(
        host.xcall_send("other", "m", b"{}"),
        Ok(Err(XCALL_TOO_MANY.to_owned()))
    );
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.xcalls.len(), MAX_XCALLS);
    assert_eq!(out.xcalls[0].method, "deliver");

    let mut failed = core_for(&state, &inv(InvocationKind::Call));
    failed.xcall_send("other", "m", b"{}").unwrap().unwrap();
    let out = failed.finish(
        Status::AppError {
            code: "No".into(),
            message: "{}".into(),
        },
        Vec::new(),
        Usage::default(),
    );
    assert!(out.xcalls.is_empty(), "a failed run sends nothing");

    for kind in [
        InvocationKind::View,
        InvocationKind::Action,
        InvocationKind::Migrate,
    ] {
        let mut host = core_for(&state, &inv(kind));
        assert!(host.xcall_send("other", "m", b"{}").is_err(), "{kind:?}");
    }
    let mut delivery = core_for(&state, &inv(InvocationKind::XcallDeliver));
    assert_eq!(delivery.xcall_send("other", "m", b"{}"), Ok(Ok(())));
}

#[test]
fn the_abi_reads_which_apps_a_method_allows() {
    let abi = Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "fromAny": { "kind": "call", "allowApps": ["*"] },
            "fromOne": { "kind": "call", "allowApps": ["app-a"] },
            "fromNone": { "kind": "call" },
        },
    }))
    .unwrap();
    assert!(abi.methods["fromAny"].allows_app("anything"));
    assert!(abi.methods["fromOne"].allows_app("app-a"));
    assert!(!abi.methods["fromOne"].allows_app("app-b"));
    assert!(!abi.methods["fromNone"].allows_app("app-a"));
}

/// Records what an action asked of the node.
#[derive(Default)]
struct Runner {
    calls: std::sync::Mutex<Vec<(String, String)>>,
}

impl ActionHost for Runner {
    fn key(&self) -> String {
        "a.1.1.0".to_owned()
    }
    fn view(&self, method: &str, _args: &[u8]) -> Result<Vec<u8>, String> {
        Ok(format!("\"{method}\"").into_bytes())
    }
    fn call(&self, method: &str, _args: &[u8], key: &str) -> Result<Vec<u8>, String> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_owned(), key.to_owned()));
        Ok(b"null".to_vec())
    }
}

struct Echo;

impl HttpHost for Echo {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, String> {
        Ok(HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: request.url.clone().into_bytes(),
        })
    }
}

fn get(url: &str) -> HttpRequest {
    HttpRequest {
        method: "GET".into(),
        url: url.into(),
        headers: Vec::new(),
        body: Vec::new(),
    }
}

#[test]
fn actions_send_http_and_calls_record_what_they_send() {
    let state = base(&[(b"k", b"v")]);
    let runner = Arc::new(Runner::default());
    let mut action = core_for(&state, &inv(InvocationKind::Action))
        .with_action(Arc::clone(&runner) as Arc<dyn ActionHost>)
        .with_http(Arc::new(Echo));
    assert!(
        action.storage_get(b"k").is_err(),
        "an action has no state access"
    );
    assert_eq!(action.action_key().unwrap(), "a.1.1.0");
    assert_eq!(
        action.action_view("company", b"{}"),
        Ok(Ok(b"\"company\"".to_vec()))
    );
    // The node's reserved views and commands are never an action's, and reach no host.
    for reserved in ["__secrets", "__run", "__pipeline_run"] {
        assert_eq!(
            action.action_view(reserved, b"{}"),
            Ok(Err(calimero_app_host::ACTION_RESERVED_METHOD.to_owned()))
        );
    }
    assert_eq!(
        action.action_call("__upgrade", b"{}"),
        Ok(Err(calimero_app_host::ACTION_RESERVED_METHOD.to_owned()))
    );
    assert!(runner.calls.lock().unwrap().is_empty());
    // The same call twice gets two keys; a retry would get the same two.
    action.action_call("apply", b"{}").unwrap().unwrap();
    action.action_call("apply", b"{}").unwrap().unwrap();
    action.action_call("apply", b"{\"x\":1}").unwrap().unwrap();
    let calls = runner.calls.lock().unwrap().clone();
    assert_eq!(calls[0].1, subcall_key("a.1.1.0", "apply", b"{}", 0));
    assert_eq!(calls[1].1, subcall_key("a.1.1.0", "apply", b"{}", 1));
    assert_eq!(calls[2].1, subcall_key("a.1.1.0", "apply", b"{\"x\":1}", 0));
    let sent = action
        .http_send(&get("https://enrich.test/v1"))
        .unwrap()
        .unwrap();
    assert_eq!(sent.body, b"https://enrich.test/v1");

    // An action's exchanges are not recorded: it has no entry of its own.
    let out = action.finish(Status::Ok, Vec::new(), Usage::default());
    assert!(out.http.is_empty());

    // A call has no action context; it sends HTTP and records the exchange for its entry,
    // whatever its status. Views and `init` send none.
    let mut call = core_for(&state, &inv(InvocationKind::Call))
        .with_action(Arc::clone(&runner) as Arc<dyn ActionHost>)
        .with_http(Arc::new(Echo));
    assert!(call.action_key().is_err());
    assert!(call.action_call("apply", b"{}").is_err());
    let mut big = get("https://enrich.test/v1");
    big.method = "POST".into();
    big.body = vec![b'x'; calimero_app_host::MAX_RECORDED_BODY_BYTES + 10];
    assert_eq!(
        call.http_send(&big).unwrap().unwrap().body,
        b"https://enrich.test/v1"
    );
    let out = call.finish(
        Status::AppError {
            code: "Nope".into(),
            message: String::new(),
        },
        Vec::new(),
        Usage::default(),
    );
    assert_eq!(out.http.len(), 1);
    assert_eq!(
        out.http[0].request.body.len(),
        calimero_app_host::MAX_RECORDED_BODY_BYTES
    );
    assert_eq!(
        out.http[0].request_body_len,
        calimero_app_host::MAX_RECORDED_BODY_BYTES + 10
    );
    assert_eq!(out.http[0].response.as_ref().unwrap().status, 200);
    for kind in [InvocationKind::View, InvocationKind::Init] {
        let mut run = core_for(&state, &inv(kind)).with_http(Arc::new(Echo));
        assert!(
            run.http_send(&get("https://enrich.test/v1")).is_err(),
            "{kind:?}"
        );
    }
    let mut view = core_for(&state, &inv(InvocationKind::View)).with_http(Arc::new(Echo));
    assert!(view.start_action("enrich", b"{}").is_err());
    assert_eq!(DEFAULT_ACTION_WALL_SECS, 10);
}

/// An outbound host that answers after `delay`, counting what it was sent.
struct Slow {
    delay: Duration,
    sent: std::sync::Mutex<u32>,
}

impl HttpHost for Slow {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, String> {
        *self.sent.lock().unwrap() += 1;
        std::thread::sleep(self.delay);
        Echo.send(request)
    }
}

/// The run's deadline holds in host calls too. A call that comes back past it ends the
/// run `Timeout` (`WALL_CLOCK_EXCEEDED`, as the engine's own deadline does), whatever the
/// guest would do next, and one made past it is not sent; within it, nothing changes.
#[test]
fn a_host_call_past_the_runs_deadline_ends_it_timed_out() {
    let state = base(&[]);
    let slow = Arc::new(Slow {
        delay: Duration::from_millis(50),
        sent: std::sync::Mutex::new(0),
    });
    let mut run = core_for(&state, &inv(InvocationKind::Call))
        .with_http(Arc::clone(&slow) as Arc<dyn HttpHost>)
        .with_deadline(Instant::now() + Duration::from_millis(20));
    let e = run.http_send(&get("https://enrich.test/v1")).unwrap_err();
    assert_eq!(e.0, WALL_CLOCK_EXCEEDED);
    assert!(run.http_send(&get("https://enrich.test/v2")).is_err());
    assert_eq!(
        *slow.sent.lock().unwrap(),
        1,
        "nothing is sent past the deadline"
    );
    // Whatever status the engine reports for the trap, the run timed out.
    let out = run.finish(
        Status::Trap {
            kind: TrapKind::HostDenied,
            detail: WALL_CLOCK_EXCEEDED.to_owned(),
        },
        Vec::new(),
        Usage::default(),
    );
    assert_eq!(
        out.status,
        Status::Trap {
            kind: TrapKind::Timeout,
            detail: WALL_CLOCK_EXCEEDED.to_owned(),
        }
    );
    assert!(out.http.is_empty(), "a timed-out exchange is not recorded");

    let mut within = core_for(&state, &inv(InvocationKind::Call))
        .with_http(slow as Arc<dyn HttpHost>)
        .with_deadline(Instant::now() + Duration::from_secs(60));
    assert!(within
        .http_send(&get("https://enrich.test/v1"))
        .unwrap()
        .is_ok());
    let out = within.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.status, Status::Ok);
    assert_eq!(out.http.len(), 1);
}

#[test]
fn started_actions_leave_only_with_an_ok_run() {
    let state = base(&[]);
    let mut host = core_for(&state, &inv(InvocationKind::Call));
    let id = host.start_action("enrich", b"{}").unwrap().unwrap();
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.actions.len(), 1);
    assert_eq!(out.actions[0].id, id);
    let mut host = core_for(&state, &inv(InvocationKind::Call));
    host.start_action("enrich", b"{}").unwrap().unwrap();
    let out = host.finish(
        Status::Trap {
            kind: calimero_app_host::TrapKind::Fault,
            detail: String::new(),
        },
        Vec::new(),
        Usage::default(),
    );
    assert!(out.actions.is_empty());
}

/// A node's reach into other apps, recording what it was asked.
#[derive(Default)]
struct OtherApps {
    calls: std::sync::Mutex<Vec<(String, String, String)>>,
    /// Each batch it was handed, by the length of the list.
    batches: std::sync::Mutex<Vec<usize>>,
}

impl calimero_app_host::XcallHost for OtherApps {
    fn key(&self) -> String {
        "run-key".to_owned()
    }
    fn call(&self, app: &str, method: &str, _args: &[u8], key: &str) -> Result<Vec<u8>, String> {
        self.calls
            .lock()
            .unwrap()
            .push((app.to_owned(), method.to_owned(), key.to_owned()));
        if method == "huge" {
            return Ok(vec![
                b' ';
                calimero_app_host::MAX_SYNC_XCALL_RESULT_BYTES + 1
            ]);
        }
        Ok(b"true".to_vec())
    }
    fn view(&self, app: &str, method: &str, _args: &[u8]) -> Result<Vec<u8>, String> {
        Ok(format!("\"{app}.{method}\"").into_bytes())
    }
    fn batch(&self, requests: &[calimero_app_host::SyncXcall<'_>]) -> Vec<Result<Vec<u8>, String>> {
        self.batches.lock().unwrap().push(requests.len());
        requests
            .iter()
            .map(|r| match r.key {
                Some(key) => self.call(r.app, r.method, r.args, key),
                None => self.view(r.app, r.method, r.args),
            })
            .collect()
    }
}

fn request(
    kind: calimero_app_host::XcallKind,
    app: &str,
    method: &str,
) -> calimero_app_host::XcallRequest {
    calimero_app_host::XcallRequest {
        kind,
        app: app.to_owned(),
        method: method.to_owned(),
        args: b"{}".to_vec(),
    }
}

#[test]
fn a_batch_is_checked_counted_and_keyed_as_the_same_xcalls_in_sequence() {
    use calimero_app_host::XcallKind::{Call, View};
    use calimero_app_host::{
        sync_xcall_key, MAX_SYNC_XCALLS, XCALL_BAD_TARGET, XCALL_SYNC_SELF, XCALL_SYNC_TOO_MANY,
        XCALL_SYNC_UNAVAILABLE,
    };
    let state = base(&[]);
    let apps = Arc::new(OtherApps::default());
    let with = |kind| {
        core_for(&state, &inv(kind))
            .with_xcall_host(Arc::clone(&apps) as Arc<dyn calimero_app_host::XcallHost>)
    };

    // One call before the batch, then a batch of two identical calls, a view, the app
    // itself and a reserved method: answers in order, refusals in place.
    let mut run = with(InvocationKind::Call);
    run.xcall_call("captcha", "verify", b"{}").unwrap().unwrap();
    let answers = run
        .xcall_batch(&[
            request(Call, "captcha", "verify"),
            request(View, "captcha", "status"),
            request(Call, "captcha", "verify"),
            request(Call, "app", "verify"),
            request(Call, "captcha", "__upgrade"),
        ])
        .unwrap();
    assert_eq!(
        answers,
        vec![
            Ok(b"true".to_vec()),
            Ok(b"\"captcha.status\"".to_vec()),
            Ok(b"true".to_vec()),
            Err(XCALL_SYNC_SELF.to_owned()),
            Err(XCALL_BAD_TARGET.to_owned()),
        ]
    );
    // The node got the three that passed in one batch; the calls' keys are the ones the
    // same calls made one after another would have had (occurrences 1 and 2).
    assert_eq!(*apps.batches.lock().unwrap(), vec![3]);
    let keys: Vec<String> = apps
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|c| c.2.clone())
        .collect();
    assert_eq!(
        keys,
        (0..3)
            .map(|n| sync_xcall_key("run-key", "captcha", "verify", b"{}", n))
            .collect::<Vec<_>>()
    );
    // A call after the batch carries on the count.
    run.xcall_call("captcha", "verify", b"{}").unwrap().unwrap();
    assert_eq!(
        apps.calls.lock().unwrap()[3].2,
        sync_xcall_key("run-key", "captcha", "verify", b"{}", 3)
    );

    // Each request counts: 2 + 13 made, so a batch of two would pass 16 and is refused
    // whole, nothing counted; one more still fits, then nothing does.
    let mut busy = with(InvocationKind::Call);
    for _ in 0..MAX_SYNC_XCALLS - 3 {
        busy.xcall_view("captcha", "status", b"{}")
            .unwrap()
            .unwrap();
    }
    let two = [
        request(View, "captcha", "status"),
        request(View, "other", "status"),
    ];
    busy.xcall_batch(&two)
        .unwrap()
        .into_iter()
        .for_each(|a| drop(a.unwrap()));
    let refused = busy
        .xcall_batch(&[two[0].clone(), two[1].clone(), request(Call, "app", "x")])
        .unwrap();
    assert_eq!(
        refused,
        vec![
            Err(XCALL_SYNC_TOO_MANY.to_owned()),
            Err(XCALL_SYNC_TOO_MANY.to_owned()),
            Err(XCALL_SYNC_SELF.to_owned()),
        ]
    );
    busy.xcall_batch(&two[..1]).unwrap()[0].clone().unwrap();
    assert_eq!(
        busy.xcall_batch(&two[..1]).unwrap(),
        vec![Err(XCALL_SYNC_TOO_MANY.to_owned())]
    );

    // An empty batch answers nothing and reaches nothing.
    let before = apps.batches.lock().unwrap().len();
    assert_eq!(with(InvocationKind::Call).xcall_batch(&[]), Ok(Vec::new()));
    assert_eq!(apps.batches.lock().unwrap().len(), before);

    // Views batch views only; a call in a view's batch, or any batch where synchronous
    // xcalls are not made, is refused outright.
    assert!(with(InvocationKind::View)
        .xcall_batch(&[request(View, "captcha", "status")])
        .is_ok());
    assert!(with(InvocationKind::View)
        .xcall_batch(&[
            request(View, "captcha", "status"),
            request(Call, "captcha", "verify")
        ])
        .is_err());
    for kind in [InvocationKind::XcallDeliver, InvocationKind::Init] {
        assert!(with(kind)
            .xcall_batch(&[request(View, "captcha", "status")])
            .is_err());
    }
    // Without the node's host, each request is told so.
    assert_eq!(
        core_for(&state, &inv(InvocationKind::Call)).xcall_batch(&[
            request(View, "captcha", "status"),
            request(View, "app", "x")
        ]),
        Ok(vec![
            Err(XCALL_SYNC_UNAVAILABLE.to_owned()),
            Err(XCALL_SYNC_SELF.to_owned()),
        ])
    );
}

#[test]
fn synchronous_xcalls_are_keyed_bounded_and_one_hop_deep() {
    use calimero_app_host::{
        sync_xcall_key, MAX_SYNC_XCALLS, XCALL_SYNC_SELF, XCALL_SYNC_TOO_MANY,
        XCALL_SYNC_UNAVAILABLE,
    };
    let state = base(&[]);
    let apps = Arc::new(OtherApps::default());
    let with = |kind| {
        core_for(&state, &inv(kind))
            .with_xcall_host(Arc::clone(&apps) as Arc<dyn calimero_app_host::XcallHost>)
    };
    let mut call = with(InvocationKind::Call);
    assert_eq!(
        call.xcall_call("captcha", "verify", b"{}"),
        Ok(Ok(b"true".to_vec()))
    );
    call.xcall_call("captcha", "verify", b"{}")
        .unwrap()
        .unwrap();
    assert_eq!(
        call.xcall_view("captcha", "status", b"{}"),
        Ok(Ok(b"\"captcha.status\"".to_vec()))
    );
    // Identical calls get keys by occurrence, so a re-run of the caller replays both.
    let calls = apps.calls.lock().unwrap().clone();
    assert_eq!(
        calls[0].2,
        sync_xcall_key("run-key", "captcha", "verify", b"{}", 0)
    );
    assert_eq!(
        calls[1].2,
        sync_xcall_key("run-key", "captcha", "verify", b"{}", 1)
    );
    // Soft refusals: the app itself, a reserved method, an oversized answer.
    assert_eq!(
        call.xcall_call("app", "verify", b"{}"),
        Ok(Err(XCALL_SYNC_SELF.to_owned()))
    );
    assert!(call
        .xcall_call("captcha", "__upgrade", b"{}")
        .unwrap()
        .is_err());
    assert!(call.xcall_call("captcha", "huge", b"{}").unwrap().is_err());
    // Past the per-run cap.
    let mut busy = with(InvocationKind::Call);
    for _ in 0..MAX_SYNC_XCALLS {
        busy.xcall_view("captcha", "status", b"{}")
            .unwrap()
            .unwrap();
    }
    assert_eq!(
        busy.xcall_view("captcha", "status", b"{}"),
        Ok(Err(XCALL_SYNC_TOO_MANY.to_owned()))
    );
    // Actions call (timers too, like calls); views only read; a delivered xcall, init and a
    // migration reach nothing.
    assert!(with(InvocationKind::Action)
        .xcall_call("captcha", "verify", b"{}")
        .is_ok());
    assert!(with(InvocationKind::View)
        .xcall_call("captcha", "verify", b"{}")
        .is_err());
    assert!(with(InvocationKind::View)
        .xcall_view("captcha", "status", b"{}")
        .is_ok());
    for kind in [InvocationKind::XcallDeliver, InvocationKind::Init] {
        assert!(with(kind).xcall_call("captcha", "verify", b"{}").is_err());
        assert!(with(kind).xcall_view("captcha", "status", b"{}").is_err());
    }
    // Without the node's host, the guest is told so.
    assert_eq!(
        core_for(&state, &inv(InvocationKind::Call)).xcall_call("captcha", "verify", b"{}"),
        Ok(Err(XCALL_SYNC_UNAVAILABLE.to_owned()))
    );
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

fn core_with_mac_key(kind: InvocationKind, key: [u8; 32]) -> HostCore {
    core_for(&base(&[]), &inv(kind)).with_mac_key(key)
}

#[test]
fn a_tag_verifies_under_its_own_key_in_every_kind_but_a_migration() {
    for kind in [
        InvocationKind::Call,
        InvocationKind::View,
        InvocationKind::Action,
        InvocationKind::Init,
        InvocationKind::XcallDeliver,
    ] {
        let mut host = core_with_mac_key(kind, [1; 32]);
        let tag = host.crypto_sign(b"data").unwrap().unwrap();
        assert_eq!(tag.len(), 32, "{kind:?}");
        assert_eq!(host.crypto_verify(b"data", &tag), Ok(Ok(true)), "{kind:?}");
    }
}

#[test]
fn a_tag_does_not_verify_under_another_key_or_for_other_data() {
    let tag = core_with_mac_key(InvocationKind::Call, [1; 32])
        .crypto_sign(b"data")
        .unwrap()
        .unwrap();
    let mut other = core_with_mac_key(InvocationKind::View, [2; 32]);
    assert_eq!(other.crypto_verify(b"data", &tag), Ok(Ok(false)));
    let mut same = core_with_mac_key(InvocationKind::View, [1; 32]);
    assert_eq!(same.crypto_verify(b"datb", &tag), Ok(Ok(false)));
    let mut flipped = tag.clone();
    flipped[0] ^= 1;
    assert_eq!(same.crypto_verify(b"data", &flipped), Ok(Ok(false)));
    assert_eq!(same.crypto_verify(b"data", &tag[..31]), Ok(Ok(false)));
    assert_eq!(same.crypto_verify(b"data", &[]), Ok(Ok(false)));
}

#[test]
fn a_tag_is_deterministic() {
    let sign = || {
        core_with_mac_key(InvocationKind::Call, [1; 32])
            .crypto_sign(b"data")
            .unwrap()
    };
    assert_eq!(sign(), sign());
}

#[test]
fn data_over_the_cap_is_a_soft_error_for_sign_and_verify() {
    let mut host = core_with_mac_key(InvocationKind::Call, [1; 32]);
    let big = vec![0; MAX_CRYPTO_DATA_BYTES + 1];
    assert_eq!(
        host.crypto_sign(&big),
        Ok(Err(CRYPTO_DATA_TOO_LARGE.to_owned()))
    );
    assert_eq!(
        host.crypto_verify(&big, &[0; 32]),
        Ok(Err(CRYPTO_DATA_TOO_LARGE.to_owned()))
    );
    let edge = vec![0; MAX_CRYPTO_DATA_BYTES];
    assert!(host.crypto_sign(&edge).unwrap().is_ok());
}

#[test]
fn crypto_is_denied_in_a_migration_a_compute_run_and_a_host_without_a_key() {
    let mut migrate = core_with_mac_key(InvocationKind::Migrate, [1; 32]);
    assert!(matches!(migrate.crypto_sign(b"d"), Err(HostDenied(_))));
    assert!(matches!(
        migrate.crypto_verify(b"d", &[0; 32]),
        Err(HostDenied(_))
    ));

    let mut run = inv(InvocationKind::Action);
    run.compute = Some(ComputeCtx {
        run_id: "r".to_owned(),
        owner: "owner".to_owned(),
        inputs: Vec::new(),
    });
    let mut compute = core_for(&base(&[]), &run).with_mac_key([1; 32]);
    assert!(matches!(compute.crypto_sign(b"d"), Err(HostDenied(_))));
    assert!(matches!(
        compute.crypto_verify(b"d", &[0; 32]),
        Err(HostDenied(_))
    ));

    let mut keyless = core_for(&base(&[]), &inv(InvocationKind::Call));
    assert!(matches!(keyless.crypto_sign(b"d"), Err(HostDenied(_))));
    assert!(matches!(
        keyless.crypto_verify(b"d", &[0; 32]),
        Err(HostDenied(_))
    ));
}

#[test]
fn sign_and_verify_owe_fuel_for_the_bytes_they_were_handed() {
    let mut host = core_with_mac_key(InvocationKind::Call, [1; 32]);
    let data = vec![0; 4_096];
    host.crypto_sign(&data).unwrap().unwrap();
    assert!(host.take_host_fuel() >= 4_096);
    let over = vec![0; MAX_CRYPTO_DATA_BYTES + 1];
    let _ = host.crypto_verify(&over, &[]);
    assert!(host.take_host_fuel() >= over.len() as u64);
}

/// A name starting with `__` belongs to the node (`__secrets`, `__run`): no release declares one,
/// public or not.
#[test]
fn an_abi_declaring_a_node_reserved_name_is_refused() {
    for name in ["__secrets", "__run", "__pipeline_run", "__anything"] {
        for method in [
            json!({ "kind": "view" }),
            json!({ "kind": "view", "publicView": true }),
            json!({ "kind": "call" }),
        ] {
            let abi = json!({ "abiVersion": 1, "methods": { name: method } });
            assert!(
                matches!(Abi::from_json(&abi), Err(PrepareError::BadAbi(_))),
                "{name}"
            );
        }
    }
    let plain = json!({ "abiVersion": 1, "methods": { "a__b": { "kind": "view" } } });
    assert!(Abi::from_json(&plain).is_ok());
}
