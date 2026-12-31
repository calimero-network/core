//! Storage writes: who may write, the per-run write and byte limits, `storage.add`, key caps.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calimero_app_host::{
    stored_key, Entries, HostCore, HostDenied, InvocationKind, ReadFault, RunLimit, RunLimitKind,
    StateView, Status, TrapKind, Usage, GENERATION, MAX_KEY_BYTES, MAX_RUN_BYTES, MAX_WRITES,
    STATE_UNAVAILABLE,
};

use crate::common::{base, cbor, core_for, event, inv, NoDirectory};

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

/// State on a disk: a read from memory alone finds nothing there, and `broken` answers no read.
struct OnDisk {
    broken: bool,
    held: BTreeMap<Vec<u8>, Vec<u8>>,
}

impl OnDisk {
    fn fault(&self, cached: bool) -> Result<(), ReadFault> {
        match (cached, self.broken) {
            (true, _) => Err(ReadFault::NotCached),
            (false, true) => Err(ReadFault::Failed),
            (false, false) => Ok(()),
        }
    }
}

impl StateView for OnDisk {
    fn get(&self, key: &[u8], cached: bool) -> Result<Option<Vec<u8>>, ReadFault> {
        self.fault(cached)?;
        StateView::get(&self.held, key, cached)
    }

    fn range<'s>(&'s self, start: &[u8], end: &[u8], reverse: bool, cached: bool) -> Entries<'s> {
        let entries = StateView::range(&self.held, start, end, reverse, cached);
        // The fault meets the scan after its first entry.
        Box::new(entries.enumerate().map(move |(i, entry)| {
            if i > 0 {
                self.fault(cached)?;
            }
            entry
        }))
    }
}

fn on_disk(broken: bool) -> HostCore {
    let held = base(&[(b"a", &cbor(1)), (b"b", &cbor(2))]);
    let state = Arc::new(OnDisk { broken, held });
    let inv = inv(InvocationKind::Call);
    HostCore::new("app", state, 0, inv, Arc::new(NoDirectory)).unwrap()
}

type Read = fn(&mut HostCore) -> Result<(), HostDenied>;

const READS: [Read; 3] = [
    |h| h.storage_get(b"a").map(drop),
    |h| h.storage_add(b"a", 1).map(drop),
    |h| {
        let cursor = h.range_open(b"", b"", false)?;
        h.range_next(cursor, 10).map(drop)
    },
];

/// A read the state cannot answer ends the run, whatever the guest makes of it: read as an
/// absent key, it would let the run write from a state that never was.
#[test]
fn a_read_that_fails_ends_the_run_as_unavailable() {
    for read in READS {
        let mut host = on_disk(true);
        assert_eq!(
            read(&mut host),
            Err(HostDenied(STATE_UNAVAILABLE.to_owned()))
        );
        let out = host.finish(Status::Ok, Vec::new(), Usage::default());
        assert!(
            matches!(&out.status, Status::Trap { kind: TrapKind::Unavailable, detail }
                if detail == STATE_UNAVAILABLE),
            "{:?}",
            out.status
        );
    }
}

/// An attempt, which runs on an async worker, never waits for the disk: it ends, and the run
/// made in full reads the same key.
#[test]
fn an_attempt_leaves_a_read_from_the_disk_to_the_full_run() {
    for read in READS {
        let mut attempt = on_disk(false).with_attempt(Instant::now() + Duration::from_secs(60));
        let over = read(&mut attempt).unwrap_err();
        assert_ne!(over.0, STATE_UNAVAILABLE);
        assert_eq!(read(&mut on_disk(false)), Ok(()));
    }
}
