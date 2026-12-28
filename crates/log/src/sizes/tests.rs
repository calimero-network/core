//! Each size is compared with a scan of the rows it counts, after everything that changes them.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use openraft::async_runtime::WatchReceiver;
use openraft::storage::{IOFlushed, RaftLogStorage, RaftStateMachine};
use openraft::{EntryPayload, RaftSnapshotBuilder};
use tokio::sync::watch;

use super::*;
use crate::machine::{
    replace_state, replace_state_rows, PortableRow, SnapshotData, SnapshotFile, StateMachine,
};
use crate::store::{log_key, LogStore, CUT_READ_BYTES};
use crate::types::{Bytes, Entry, LogId};
use crate::{BoxFuture, Config, Engine, Machine, NodeId, Proposal, RpcRequest, RpcResponse};
use crate::{LogBudget, StateTx, Transport};

/// Any log is over it.
const NO_LOG: LogBudget = LogBudget { min: 0, max: 0 };
const KEY: [u8; 32] = [3; 32];
const GROUP: GroupId = 7;

/// `k=v` sets row `k`, and `k` alone deletes it.
struct Rows;

impl Machine for Rows {
    fn apply(&mut self, _index: u64, command: &[u8], state: &mut StateTx<'_>) -> Vec<u8> {
        let mut parts = command.splitn(2, |b| *b == b'=');
        let key = parts.next().unwrap_or_default().to_vec();
        match parts.next() {
            Some(v) => state.put(key, v.to_vec()),
            None => state.delete(key),
        }
        Vec::new()
    }

    fn restore(&mut self, _data: &[u8]) -> eyre::Result<()> {
        Ok(())
    }
}

/// An in-memory machine: the last command is its state.
#[derive(Default)]
struct Last(Vec<u8>);

impl Machine for Last {
    const IN_MEMORY: bool = true;

    fn apply(&mut self, _index: u64, command: &[u8], _state: &mut StateTx<'_>) -> Vec<u8> {
        self.0 = command.to_vec();
        Vec::new()
    }

    fn snapshot(&self) -> eyre::Result<Vec<u8>> {
        Ok(self.0.clone())
    }

    fn restore(&mut self, data: &[u8]) -> eyre::Result<()> {
        self.0 = data.to_vec();
        Ok(())
    }
}

fn log_id(index: u64) -> LogId {
    log_id_of(1, index)
}

fn log_id_of(term: u64, index: u64) -> LogId {
    LogId::new(CommittedLeaderId { term, node_id: 1 }, index)
}

/// Every batch of every replica writes both: with field names they were a few times this.
#[test]
fn the_stored_sizes_are_small_and_read_back() {
    let state = StateBytesAt {
        index: 5_000_000,
        bytes: 300_000_000,
    };
    let log = LogBytesAt {
        last: Some(log_id_of(300, 5_000_000)),
        purged: Some(log_id_of(299, 4_900_000)),
        bytes: 60_000_000,
    };
    let (s, l) = (
        calimero_cbor::to_vec(&state).unwrap(),
        calimero_cbor::to_vec(&log).unwrap(),
    );
    assert!(s.len() <= 11 && l.len() <= 32, "{} {}", s.len(), l.len());
    assert_eq!(
        calimero_cbor::from_slice::<StateBytesAt>(&s).unwrap(),
        state
    );
    assert_eq!(calimero_cbor::from_slice::<LogBytesAt>(&l).unwrap(), log);
}

fn entry(index: u64, command: &str) -> Entry {
    Entry {
        log_id: log_id(index),
        payload: EntryPayload::Normal(Bytes(command.as_bytes().to_vec())),
    }
}

fn open_state<M: Machine>(db: &Arc<Db>, machine: M) -> StateMachine<M> {
    let applied = Arc::new(watch::channel(0).0);
    StateMachine::open(GROUP, Arc::clone(db), machine, applied).unwrap()
}

fn open_log(db: &Arc<Db>, group: GroupId) -> LogStore {
    LogStore::open(&GroupState::new(Arc::clone(db), group, 0)).unwrap()
}

/// Apply `commands` as one batch, from entry `from` on.
async fn apply<M: Machine>(sm: &mut StateMachine<M>, from: u64, commands: &[&str]) {
    try_apply(sm, from, commands).await.unwrap();
}

async fn try_apply<M: Machine>(
    sm: &mut StateMachine<M>,
    from: u64,
    commands: &[&str],
) -> Result<(), crate::types::StorageError> {
    let batch: Vec<_> = (from..)
        .zip(commands)
        .map(|(i, c)| Ok((entry(i, c), None)))
        .collect();
    sm.apply(futures_util::stream::iter(batch)).await
}

/// The state's size is known, not zero, and what a scan of its rows finds.
fn assert_state_counted(db: &Db) -> u64 {
    let kept = db.state_bytes(GROUP).unwrap();
    let scanned = db.summary().unwrap().groups[&GROUP].state_bytes;
    assert!(scanned > 0);
    assert_eq!(kept, Some(scanned));
    scanned
}

fn assert_log_counted(db: &Db) -> u64 {
    let scanned = db.summary().unwrap().groups[&GROUP].log_bytes;
    assert_eq!(db.log_bytes(GROUP).unwrap(), Some(scanned));
    scanned
}

/// Open the store again once the last holder (an append's sync, an engine) let it go.
async fn reopen(dir: &Path) -> Arc<Db> {
    for _ in 0..500 {
        if let Ok(db) = Db::open(dir, &KEY) {
            return db;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the store stays held");
}

async fn append(log: &mut LogStore, indexes: std::ops::RangeInclusive<u64>) {
    let entries: Vec<Entry> = indexes
        .map(|i| entry(i, &"x".repeat(i as usize * 10)))
        .collect();
    log.append(entries, IOFlushed::noop()).await.unwrap();
}

#[tokio::test]
async fn a_states_size_follows_its_rows_and_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = Db::open(dir.path(), &KEY).unwrap();
        let mut sm = open_state(&db, Rows);
        apply(&mut sm, 1, &["a=one", "b=two", "a=longer than one", "c=x"]).await;
        assert_state_counted(&db);
        apply(&mut sm, 5, &["b", "never there", "c=", "a=short"]).await;
        assert_state_counted(&db);
        crate::testing::fail_applies(dir.path(), GROUP, 1);
        assert!(try_apply(&mut sm, 9, &["d=lost"]).await.is_err());
        assert_state_counted(&db);
        apply(&mut sm, 9, &["d=again"]).await;
        assert_state_counted(&db);
    }
    let db = reopen(dir.path()).await;
    let mut sm = open_state(&db, Rows);
    assert_state_counted(&db);
    apply(&mut sm, 10, &["e=after", "a"]).await;
    assert_state_counted(&db);
}

/// Rows written outside the log are counted anew at the next open, with the digest.
#[tokio::test]
async fn a_state_written_outside_its_log_is_counted_at_the_next_open() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &KEY).unwrap();
    let mut sm = open_state(&db, Rows);
    apply(&mut sm, 1, &["a=one"]).await;
    let state = sm.state();
    let mut tx = StateTx::new(&state);
    tx.put(b"tool".to_vec(), b"row".to_vec());
    tx.commit().unwrap();
    assert_eq!(db.state_bytes(GROUP).unwrap(), None);
    drop(sm);
    let _sm = open_state(&db, Rows);
    assert_state_counted(&db);
}

/// A follower's install, and the two ways a restore replaces a state.
#[tokio::test]
async fn an_installed_or_restored_state_is_counted_as_written() {
    let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let leader = Db::open(from.path(), &KEY).unwrap();
    let mut sm = open_state(&leader, Rows);
    apply(&mut sm, 1, &["a=one", "b=two", "c=three"]).await;
    let snapshot = sm
        .get_snapshot_builder()
        .await
        .build_snapshot()
        .await
        .unwrap();

    let file = snapshot.snapshot.file();

    let db = Db::open(to.path(), &KEY).unwrap();
    let mut follower = open_state(&db, Rows);
    apply(&mut follower, 1, &["gone=with the install"]).await;
    let (id, path) = (file.id.clone(), crate::machine::receiving_file(&db, GROUP));
    std::fs::copy(&file.path, &path).unwrap();
    let received = SnapshotData::File(SnapshotFile { id, path });
    follower
        .install_snapshot(&snapshot.meta, received)
        .await
        .unwrap();
    let installed = assert_state_counted(&db);
    assert_eq!(Some(installed), leader.state_bytes(GROUP).unwrap());
    apply(&mut follower, 4, &["d=four", "a"]).await;
    assert_state_counted(&db);

    let (state, shared) = (follower.state(), follower.shared());
    let _rows = replace_state(&state, &shared, GROUP, &file.id, &file.path, |_k, v| {
        Ok(Some(v))
    })
    .unwrap();
    assert_eq!(assert_state_counted(&db), installed);
    apply(&mut follower, 6, &["e=five"]).await;
    assert_state_counted(&db);

    let _rows = replace_state_rows(&state, &shared, |put| {
        put(PortableRow::Plain {
            key: b"plain".to_vec(),
            value: b"row".to_vec(),
        })?;
        put(PortableRow::Hidden {
            tag: 9,
            key: b"hidden".to_vec(),
            value: b"row".to_vec(),
        })
    })
    .unwrap();
    assert_state_counted(&db);
    apply(&mut follower, 7, &["f=six"]).await;
    assert_state_counted(&db);
}

#[tokio::test]
async fn an_in_memory_machines_size_is_its_checkpoints() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &KEY).unwrap();
    let mut sm = open_state(&db, Last::default());
    for (index, state) in [(1, "a state"), (2, "a longer state")] {
        apply(&mut sm, index, &[state]).await;
        let mut builder = sm.get_snapshot_builder().await;
        let _built = builder.build_snapshot().await.unwrap();
        assert_state_counted(&db);
    }
}

#[tokio::test]
async fn a_logs_size_follows_append_truncate_purge_and_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = Db::open(dir.path(), &KEY).unwrap();
        // A neighbour's entries are never counted.
        let mut other = open_log(&db, GROUP + 1);
        append(&mut other, 1..=3).await;
        let mut log = open_log(&db, GROUP);
        append(&mut log, 1..=10).await;
        let all = assert_log_counted(&db);
        log.truncate_after(Some(log_id(7))).await.unwrap();
        let cut = assert_log_counted(&db);
        assert!(0 < cut && cut < all);
        append(&mut log, 8..=12).await;
        assert_log_counted(&db);
        log.purge(log_id(5)).await.unwrap();
        assert!(assert_log_counted(&db) > 0);
    }
    let db = reopen(dir.path()).await;
    let mut log = open_log(&db, GROUP);
    append(&mut log, 13..=14).await;
    assert_log_counted(&db);
    log.truncate_after(None).await.unwrap();
    assert_eq!(assert_log_counted(&db), 0);
}

/// A purge records how far it goes, then deletes: a crash between the two leaves entries the
/// size may not cover, so they are counted again.
#[tokio::test]
async fn a_log_whose_purge_was_cut_short_is_counted_again() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &KEY).unwrap();
    append(&mut open_log(&db, GROUP), 1..=10).await;
    db.put_meta(GROUP, "purged", &log_id(6)).unwrap();
    let mut log = open_log(&db, GROUP);
    assert_eq!(db.log_bytes(GROUP).unwrap(), None);
    log.count(&|| false).unwrap();
    let before = assert_log_counted(&db);
    log.purge(log_id(8)).await.unwrap();
    assert!(assert_log_counted(&db) < before);
}

/// A release that keeps no sizes leaves the row behind: a log it changed since is counted again.
#[tokio::test]
async fn a_log_an_older_release_changed_is_counted_again() {
    type Change = fn(&Db, &mut Transaction);
    let changes: [(&str, Change); 3] = [
        ("appended", |_, tx| put_raw(tx, &entry(11, "eleven"))),
        ("replaced up to the same index", |_, tx| {
            let mut other = entry(10, "of a later term");
            other.log_id = log_id_of(2, 10);
            put_raw(tx, &other);
        }),
        ("purged", |db, tx| {
            db.stage_meta(tx, GROUP, "purged", &log_id(1)).unwrap();
            tx.raw_delete(Column::Log, log_key(GROUP, 1));
        }),
    ];
    for (what, change) in changes {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &KEY).unwrap();
        append(&mut open_log(&db, GROUP), 1..=10).await;
        let _same = open_log(&db, GROUP);
        assert_log_counted(&db);
        let mut tx = Transaction::default();
        change(&db, &mut tx);
        db.commit(&tx, false).unwrap();
        let log = open_log(&db, GROUP);
        assert_eq!(db.log_bytes(GROUP).unwrap(), None, "{what}");
        log.count(&|| false).unwrap();
        assert_log_counted(&db);
    }
}

fn put_raw(tx: &mut Transaction, e: &Entry) {
    let row = calimero_cbor::to_vec_in_order(e).unwrap();
    tx.raw_put(Column::Log, log_key(GROUP, e.log_id.index), row);
}

/// A size put off by 1000 shows which entries a purge read: it stays off when they are the ones
/// that go, and is right again when they are the ones that stay.
#[tokio::test]
async fn a_purge_reads_the_fewer_entries() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &KEY).unwrap();
    let mut log = open_log(&db, GROUP);
    append(&mut log, 1..=20).await;
    let off = log.lock_size().tally.plus(1000);
    log.lock_size().tally = off;
    // The entries before the last purge do not count as going again.
    for through in [5, 11] {
        log.purge(log_id(through)).await.unwrap();
        let scanned = db.summary().unwrap().groups[&GROUP].log_bytes;
        assert_eq!(db.log_bytes(GROUP).unwrap(), Some(scanned + 1000));
    }
    log.purge(log_id(17)).await.unwrap();
    assert_log_counted(&db);
}

/// A cut does not read past its bound: the size is given up, a count under way with it, and a
/// new count is asked for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_of_much_log_leaves_its_size_to_a_count() {
    let entries = |from: u64, n: u64| -> Vec<Entry> {
        let big = "x".repeat(CUT_READ_BYTES as usize / 4);
        (from..from + n).map(|i| entry(i, &big)).collect()
    };
    type Cut = fn(LogStore) -> BoxFuture<()>;
    let cuts: [(&str, Cut); 3] = [
        ("those that go", |mut log| {
            Box::pin(async move { log.purge(log_id(6)).await.unwrap() })
        }),
        ("those that stay", |mut log| {
            Box::pin(async move { log.purge(log_id(10)).await.unwrap() })
        }),
        ("a truncation", |mut log| {
            Box::pin(async move { log.truncate_after(Some(log_id(10))).await.unwrap() })
        }),
    ];
    for (what, cut) in cuts {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &KEY).unwrap();
        let mut log = open_log(&db, GROUP);
        log.append(entries(1, 18), IOFlushed::noop()).await.unwrap();
        cut(log.clone()).await;
        assert_eq!(db.log_bytes(GROUP).unwrap(), None, "{what}");
        let state = log.state();
        tokio::time::timeout(Duration::from_secs(5), state.flags.recount.notified())
            .await
            .expect(what);

        let handle = tokio::runtime::Handle::current();
        let again = Cell::new(false);
        log.append(entries(30, 12), IOFlushed::noop())
            .await
            .unwrap();
        log.count(&|| {
            if !again.replace(true) {
                let mut log = log.clone();
                tokio::task::block_in_place(|| {
                    handle.block_on(async { log.truncate_after(Some(log_id(32))).await.unwrap() });
                });
            }
            false
        })
        .unwrap();
        assert_eq!(db.log_bytes(GROUP).unwrap(), None, "{what}: a void count");
        log.count(&|| false).unwrap();
        assert_log_counted(&db);
    }
}

/// What a cut measured before says the size, also when openraft makes it at an earlier index
/// first, or only at a later one.
#[tokio::test]
async fn a_cut_of_much_log_measured_before_keeps_its_size() {
    let big = "x".repeat(CUT_READ_BYTES as usize / 4);
    for cuts in [&[6, 10][..], &[10]] {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &KEY).unwrap();
        let mut log = open_log(&db, GROUP);
        let entries: Vec<Entry> = (1..=24).map(|i| entry(i, &big)).collect();
        log.append(entries, IOFlushed::noop()).await.unwrap();
        for through in [6, 10] {
            log.measure(through).unwrap();
        }
        for through in cuts {
            log.purge(log_id(*through)).await.unwrap();
            assert_log_counted(&db);
        }
        log.measure(17).unwrap();
        log.purge(log_id(17)).await.unwrap();
        assert_log_counted(&db);
    }
}

/// A size row that does not decode is a missing one: the group opens and counts again.
#[tokio::test]
async fn a_size_row_that_does_not_decode_is_counted_again() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &KEY).unwrap();
    let mut sm = open_state(&db, Rows);
    apply(&mut sm, 1, &["a=one"]).await;
    append(&mut open_log(&db, GROUP), 1..=3).await;
    drop(sm);
    for name in [STATE_BYTES_META, LOG_BYTES_META] {
        db.put_meta(GROUP, name, &"no size").unwrap();
    }
    let sm = open_state(&db, Rows);
    let log = open_log(&db, GROUP);
    assert_eq!(db.state_bytes(GROUP).unwrap(), None);
    assert_eq!(db.log_bytes(GROUP).unwrap(), None);
    count_state(&sm.state(), &sm.shared(), &|| false).unwrap();
    log.count(&|| false).unwrap();
    assert_state_counted(&db);
    assert_log_counted(&db);
}

/// The cadence judges by the state at the last snapshot, so growth does not put the next one
/// off; by the state now once it shrank; and by the file where the record has no size.
#[tokio::test]
async fn the_cadence_judges_by_the_state_at_the_last_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &KEY).unwrap();
    let mut sm = open_state(&db, Rows);
    let judged_by = || crate::machine::last_snapshot(&db, GROUP).unwrap();
    apply(&mut sm, 1, &["a=one", "b=two"]).await;
    assert_eq!(judged_by(), None);
    let mut builder = sm.get_snapshot_builder().await;
    let built = builder.build_snapshot().await.unwrap().snapshot.file();
    let then = assert_state_counted(&db);
    assert_eq!(judged_by(), Some((2, then)));
    apply(&mut sm, 3, &["c=much more than before"]).await;
    assert!(assert_state_counted(&db) > then);
    assert_eq!(judged_by(), Some((2, then)));
    apply(&mut sm, 4, &["c", "b"]).await;
    let now = assert_state_counted(&db);
    assert!(now < then);
    assert_eq!(judged_by(), Some((2, now)));

    db.put_meta(GROUP, STATE_BYTES_META, &"no size").unwrap();
    assert_eq!(judged_by(), Some((2, then)));
    // The record says all of it: the file need not be there.
    let aside = dir.path().join("aside");
    std::fs::rename(&built.path, &aside).unwrap();
    assert_eq!(judged_by(), Some((2, then)));
    std::fs::rename(&aside, &built.path).unwrap();

    // The record as a release without the size reads it, and writes it.
    #[derive(Serialize, Deserialize)]
    struct Before {
        meta: crate::types::SnapshotMeta,
        id: String,
        file: String,
    }
    let record: Before = db.get_meta(GROUP, "snapshot").unwrap().unwrap();
    assert_eq!(record.id, built.id);
    db.put_meta(GROUP, "snapshot", &record).unwrap();
    forget_sizes(&db);
    let file = std::fs::metadata(&built.path).unwrap().len();
    assert_eq!(judged_by(), Some((2, file)));
}

/// A build reads every row, so it corrects a size that drifted and one not counted yet.
#[tokio::test]
async fn a_snapshot_build_corrects_the_states_size() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &KEY).unwrap();
    let mut sm = open_state(&db, Rows);
    apply(&mut sm, 1, &["a=one", "b=two"]).await;
    let right = sm.shared().read().unwrap().size;
    for (index, wrong) in [(3, right.plus(100)), (4, right.forget())] {
        sm.shared().write().unwrap().size = wrong;
        apply(&mut sm, index, &["a=three"]).await;
        let scanned = db.summary().unwrap().groups[&GROUP].state_bytes;
        assert_ne!(db.state_bytes(GROUP).unwrap(), Some(scanned));
        let mut builder = sm.get_snapshot_builder().await;
        let _built = builder.build_snapshot().await.unwrap();
        assert_state_counted(&db);
        apply(&mut sm, index, &["b=four"]).await;
        assert_state_counted(&db);
    }
}

/// Between a build's read of the rows and its correction of their size, an entry applies: the
/// correction takes it in. A group removed there stays removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_build_corrects_the_size_the_state_has_by_then() {
    for removed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(dir.path(), &KEY).unwrap();
        let mut sm = open_state(&db, Rows);
        apply(&mut sm, 1, &["a=one", "b=two"]).await;
        let (state, shared) = (sm.state(), sm.shared());
        {
            let mut st = shared.write().unwrap();
            st.size = st.size.plus(100);
        }
        crate::testing::hold_build(dir.path(), GROUP, crate::testing::BuildPoint::Settle);
        let mut builder = sm.get_snapshot_builder().await;
        let building = tokio::spawn(async move { builder.build_snapshot().await.map(drop) });
        until("the build has read the rows", || {
            crate::testing::build_waiting(dir.path(), GROUP)
        })
        .await;
        if removed {
            // As `RpcTarget::drop_data` does.
            let _applied = shared.write().unwrap();
            state.flags.removed.store(true, Ordering::Release);
            db.drop_group(GROUP).unwrap();
        } else {
            apply(&mut sm, 3, &["c=in between", "a"]).await;
        }
        crate::testing::release_build(dir.path(), GROUP);
        assert_eq!(building.await.unwrap().is_err(), removed);
        if removed {
            assert_eq!(db.state_bytes(GROUP).unwrap(), None);
            assert!(!db.summary().unwrap().groups.contains_key(&GROUP));
        } else {
            assert_state_counted(&db);
        }
    }
}

/// A digest that has to be taken from the rows says their size too: a kept one that differs
/// gives way, on the disk as in memory.
#[tokio::test]
async fn a_size_that_differs_from_the_rows_read_at_open_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &KEY).unwrap();
    let mut sm = open_state(&db, Rows);
    apply(&mut sm, 1, &["a=one"]).await;
    drop(sm);
    let wrong = StateBytesAt { index: 1, bytes: 1 };
    db.put_meta(GROUP, STATE_BYTES_META, &wrong).unwrap();
    db.drop_meta(GROUP, "digest").unwrap();
    let _sm = open_state(&db, Rows);
    assert_state_counted(&db);
}

/// Leave `db` as a release that keeps no sizes does.
fn forget_sizes(db: &Db) {
    db.drop_meta(GROUP, STATE_BYTES_META).unwrap();
    db.drop_meta(GROUP, LOG_BYTES_META).unwrap();
}

/// An older release's state opens without a scan, applies entries while it is counted, and
/// the count takes them in.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_releases_state_is_counted_while_entries_apply() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &KEY).unwrap();
    let mut sm = open_state(&db, Rows);
    apply(&mut sm, 1, &["a=one", "b=two", "c=three"]).await;
    drop(sm);
    forget_sizes(&db);

    let mut sm = open_state(&db, Rows);
    apply(&mut sm, 4, &["a=changed before the count"]).await;
    assert_eq!(db.state_bytes(GROUP).unwrap(), None, "not known yet");
    let (state, shared) = (sm.state(), sm.shared());

    count_state(&state, &shared, &|| true).unwrap();
    assert_eq!(db.state_bytes(GROUP).unwrap(), None, "stopped early");

    let next = Cell::new(5);
    let sm = RefCell::new(sm);
    let handle = tokio::runtime::Handle::current();
    // Asked once per row: an entry applies between every two rows the count reads.
    let applying = || {
        let i = next.replace(next.get() + 1);
        let commands = [format!("b=during {i}"), "c".to_owned(), format!("n{i}=new")];
        let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
        if i < 7 {
            let mut sm = sm.borrow_mut();
            let from = i * 10;
            tokio::task::block_in_place(|| {
                handle.block_on(async {
                    // A batch the disk refuses counts for nothing.
                    crate::testing::fail_applies(dir.path(), GROUP, 1);
                    let refused = try_apply(&mut sm, from, &["lost=batch"]).await;
                    assert!(refused.is_err());
                    apply(&mut sm, from, &commands).await;
                });
            });
        }
        false
    };
    count_state(&state, &shared, &applying).unwrap();
    assert!(next.get() > 6, "entries applied during the count");
    assert_state_counted(&db);
    apply(&mut sm.into_inner(), 100, &["z=after"]).await;
    assert_state_counted(&db);
}

/// A count of a large state leaves the block cache to the rows the calls read.
#[tokio::test]
async fn a_count_caches_no_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &KEY).unwrap();
    let mut sm = open_state(&db, Rows);
    let value = "v".repeat(4096);
    for i in 0..8 {
        let rows: Vec<_> = (0..128).map(|n| format!("k{i}-{n}={value}")).collect();
        let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
        apply(&mut sm, i * 128 + 1, &rows).await;
    }
    db.flush();

    drop((sm, db));
    let db = Db::open(dir.path(), &KEY).unwrap();
    let opened = db.memory().block_cache_bytes;
    let grown = || db.memory().block_cache_bytes.saturating_sub(opened);
    db.scan_uncached(Column::State, &[], |_, _| Ok(true))
        .unwrap();
    assert!(grown() < 1 << 20, "{} bytes of rows cached", grown());
    db.scan_pinned(Column::State, &[], |_, _| Ok(true)).unwrap();
    assert!(grown() > 1 << 20, "a plain read caches these rows");
}

/// A size left at another index is from before a release that does not keep it.
#[tokio::test]
async fn a_stale_state_size_is_dropped_at_open() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &KEY).unwrap();
    let mut sm = open_state(&db, Rows);
    apply(&mut sm, 1, &["a=one", "b=two"]).await;
    drop(sm);
    let stale = StateBytesAt { index: 1, bytes: 1 };
    db.put_meta(GROUP, STATE_BYTES_META, &stale).unwrap();
    let sm = open_state(&db, Rows);
    assert_eq!(db.state_bytes(GROUP).unwrap(), None);
    count_state(&sm.state(), &sm.shared(), &|| false).unwrap();
    assert_state_counted(&db);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_releases_log_is_counted_while_entries_come_and_go() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &KEY).unwrap();
    let mut log = open_log(&db, GROUP);
    append(&mut log, 1..=10).await;
    forget_sizes(&db);

    let mut log = open_log(&db, GROUP);
    log.truncate_after(Some(log_id(9))).await.unwrap();
    append(&mut log, 10..=11).await;
    assert_eq!(db.log_bytes(GROUP).unwrap(), None, "not known yet");
    let counting = log.clone();
    let next = Cell::new(12);
    let log = RefCell::new(log);
    let handle = tokio::runtime::Handle::current();
    let appending = || {
        let i = next.replace(next.get() + 1);
        // Asked again under the lock once the rows are read: no append then.
        if i < 16 {
            let mut log = log.borrow_mut();
            tokio::task::block_in_place(|| handle.block_on(append(&mut log, i..=i)));
        }
        false
    };
    counting.count(&appending).unwrap();
    assert!(next.get() > 13, "entries came during the count");
    assert_log_counted(&db);

    // A purge settles an uncounted log by itself, and a count under way leaves it alone.
    forget_sizes(&db);
    let mut log = open_log(&db, GROUP);
    let counting = log.clone();
    let purged = Cell::new(false);
    counting
        .count(&|| {
            if !purged.replace(true) {
                let purge = log.clone();
                tokio::task::block_in_place(|| {
                    handle.block_on(async move { { purge }.purge(log_id(8)).await.unwrap() });
                });
            }
            false
        })
        .unwrap();
    assert!(assert_log_counted(&db) > 0);
    append(&mut log, 40..=41).await;
    assert_log_counted(&db);
}

struct Nowhere;

impl Transport for Nowhere {
    fn send(
        &self,
        _target: NodeId,
        _addr: String,
        _group: GroupId,
        _request: RpcRequest,
    ) -> BoxFuture<Result<RpcResponse, String>> {
        Box::pin(async { Err("single node".to_owned()) })
    }
}

async fn engine(dir: &Path) -> (Arc<Engine>, Arc<crate::Group<Rows>>) {
    engine_with(dir, Config::default()).await
}

async fn engine_with(dir: &Path, config: Config) -> (Arc<Engine>, Arc<crate::Group<Rows>>) {
    let engine = Engine::open(1, dir, &KEY, Arc::new(Nowhere), config).unwrap();
    let group = engine.start_group(GROUP, Rows).await.unwrap();
    let voters = BTreeMap::from([(1, "node-1".to_owned())]);
    group.initialize(voters).await.unwrap();
    until("it leads", || crate::RpcTarget::leads(&*group)).await;
    (engine, group)
}

async fn propose(group: &crate::Group<Rows>, command: &str) {
    let command = command.as_bytes().to_vec();
    let _applied = group
        .propose(
            move |_, _| Proposal::Append(command.clone()),
            crate::testing::soon(),
        )
        .await
        .unwrap();
}

async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..1000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never: {what}");
}

fn both_known(engine: &Engine) -> bool {
    let sizes = (engine.state_bytes(GROUP), engine.log_bytes(GROUP));
    matches!(sizes, (Ok(Some(_)), Ok(Some(_))))
}

/// A stopped node's store with entries and rows, as an older release leaves it.
async fn older_store(dir: &Path) {
    let (first, group) = engine(dir).await;
    propose(&group, "a=one").await;
    first.shutdown().await;
    drop((first, group));
    forget_sizes(&*reopen(dir).await);
}

/// Through the engine: a node upgraded in place knows its groups' sizes soon after it starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upgraded_node_counts_its_groups() {
    let dir = tempfile::tempdir().unwrap();
    older_store(dir.path()).await;
    let (engine, _group) = engine(dir.path()).await;
    until("the sizes are counted", || both_known(&engine)).await;
    // Stopped, so nothing changes between a size and its scan.
    engine.shutdown().await;
    assert_state_counted(&engine.db);
    assert_log_counted(&engine.db);
}

/// A size below zero is never answered as 0: it is given up, and the running group counts again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_size_that_falls_below_zero_is_counted_again() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, group) = engine(dir.path()).await;
    propose(&group, "a=a row to delete").await;
    propose(&group, "b=a row to keep").await;
    until("the sizes are known", || both_known(&engine)).await;
    let below = |t: Tally| t.plus(-1_000_000);
    {
        let mut st = group.shared.write().unwrap();
        st.size = below(st.size);
    }
    propose(&group, "a").await;
    until("the state is counted again", || both_known(&engine)).await;
    {
        let mut size = group.reopen.log.lock_size();
        size.tally = below(size.tally);
    }
    propose(&group, "c=an entry").await;
    until("the log is counted again", || both_known(&engine)).await;
    engine.shutdown().await;
    assert_state_counted(&engine.db);
    assert_log_counted(&engine.db);
}

/// Holds the counts of the group's rows; a test that fails lets go too, or its runtime never ends.
struct HeldCount<'a>(&'a Path);

impl<'a> HeldCount<'a> {
    fn at(dir: &'a Path) -> Self {
        crate::testing::hold_build(dir, GROUP, crate::testing::BuildPoint::Count);
        Self(dir)
    }
}

impl Drop for HeldCount<'_> {
    fn drop(&mut self) {
        crate::testing::release_build(self.0, GROUP);
    }
}

/// A count can take hours, and starts over with the node: the log is cut meanwhile. The
/// snapshot and that cut settle both sizes, so the budget holds from there on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_whose_count_never_ends_still_cuts_its_log() {
    let dir = tempfile::tempdir().unwrap();
    older_store(dir.path()).await;
    let held = HeldCount::at(dir.path());
    let (engine, group) = engine(dir.path()).await;
    assert_eq!(engine.log_bytes(GROUP).unwrap(), None);
    let fresh_from = &group.state.flags.fresh_from;
    fresh_from.set(u64::MAX, Duration::ZERO);
    crate::RpcTarget::cut_log(&*group, LogBudget::default()).await;
    assert_eq!(fresh_from.get(), 0, "any file is sent meanwhile");
    for i in 0..1100 {
        propose(&group, &format!("a={i}")).await;
    }
    let entries = || engine.db.summary().unwrap().groups[&GROUP].log_entries;
    until("the log is cut", || entries() < 300).await;
    until("both sizes are known", || both_known(&engine)).await;
    drop(held);
    engine.shutdown().await;
}

/// Which file a follower is sent, by the log after it: the one there is, or one sealed for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_with_over_a_budget_of_log_after_it_is_sealed_anew() {
    let dir = tempfile::tempdir().unwrap();
    let log_budget = LogBudget {
        min: 4096,
        max: 1 << 20,
    };
    let config = Config {
        // A file just sealed is sent for four of these: longer than this test takes.
        election_max_ms: 5000,
        log_budget,
        ..Config::default()
    };
    let (engine, group) = engine_with(dir.path(), config).await;
    // A budget of 12 KiB, and a file larger than all the log written after it here.
    propose(&group, &format!("a={}", "v".repeat(60 * 1024))).await;
    group.snapshot_now().await.unwrap();
    until("the log is cut up to the file", || {
        engine.log_bytes(GROUP).unwrap().is_some_and(|b| b < 1024)
    })
    .await;
    let mut asked = StateMachine::reopened(
        GROUP,
        Arc::clone(&engine.db),
        group.state.clone(),
        Arc::clone(&group.shared),
        Arc::new(watch::channel(0).0),
    );
    let check = || crate::RpcTarget::cut_log(&*group, log_budget);
    let small = format!("b={}", "v".repeat(1024));

    propose(&group, &small).await;
    group.state.flags.fresh_from.set(u64::MAX, Duration::ZERO);
    check().await;
    let file = asked.get_current_snapshot().await.unwrap().unwrap();
    assert!(
        matches!(file.snapshot, SnapshotData::File(_)),
        "a short log"
    );

    for _ in 0..20 {
        propose(&group, &small).await;
    }
    check().await;
    let old = asked.get_current_snapshot().await.unwrap().unwrap();
    let SnapshotData::Pending(new) = old.snapshot else {
        panic!("a file with 20 KiB of log after it is sent");
    };
    new.seal().await.unwrap();
    // Over a budget again before openraft asks for the file it had sealed.
    for _ in 0..14 {
        propose(&group, &small).await;
    }
    check().await;
    let file = asked.get_current_snapshot().await.unwrap().unwrap();
    assert!(
        matches!(file.snapshot, SnapshotData::File(_)),
        "the new file"
    );
    engine.shutdown().await;
}

/// A follower whose transfers all fail asks again and again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_sealed_for_a_follower_is_sent_until_the_log_outgrew_the_state_or_it_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    let log_budget = LogBudget {
        min: 4096,
        max: 1 << 20,
    };
    let config = Config {
        heartbeat_ms: 20,
        election_min_ms: 50,
        election_max_ms: 100,
        log_budget,
        ..Config::default()
    };
    let (engine, group) = engine_with(dir.path(), config).await;
    // A budget of 12 KiB.
    propose(&group, &format!("a={}", "v".repeat(60 * 1024))).await;
    group.snapshot_now().await.unwrap();
    until("the log is cut up to the file", || {
        engine.log_bytes(GROUP).unwrap().is_some_and(|b| b < 1024)
    })
    .await;
    let asked = StateMachine::reopened(
        GROUP,
        Arc::clone(&engine.db),
        group.state.clone(),
        Arc::clone(&group.shared),
        Arc::new(watch::channel(0).0),
    );
    let after_20_kib = async || {
        for _ in 0..20 {
            propose(&group, &format!("b={}", "v".repeat(1024))).await;
        }
        crate::RpcTarget::cut_log(&*group, log_budget).await;
        let current = asked.clone().get_current_snapshot().await;
        current.unwrap().unwrap().snapshot
    };
    let SnapshotData::Pending(first) = after_20_kib().await else {
        panic!("the first is sealed after a budget of log");
    };
    first.seal().await.unwrap();
    tokio::time::sleep(crate::cut::reachable_within(&group.reopen.config)).await;
    let SnapshotData::File(file) = after_20_kib().await else {
        panic!("another is sealed before the log outgrew the state");
    };

    let path = file.path.to_path_buf();
    std::fs::remove_file(&path).unwrap();
    let gone = asked.clone().get_current_snapshot().await.unwrap().unwrap();
    let SnapshotData::Pending(new) = gone.snapshot else {
        panic!("a file that is gone is sent");
    };
    new.seal().await.unwrap();
    let new = asked.clone().get_current_snapshot().await.unwrap().unwrap();
    assert!(matches!(new.snapshot, SnapshotData::File(f) if f.path.exists()));
    engine.shutdown().await;
}

/// One whose entries are cut, or are cut next, hides no newer one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_snapshot_being_sent_holds_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, group) = engine(dir.path()).await;
    // The node's own checks go by the default budget, which this log never reaches.
    let budget = LogBudget {
        min: 4096,
        max: 4096,
    };
    let write = async || {
        for _ in 0..20 {
            propose(&group, &format!("a={}", "v".repeat(1024))).await;
        }
        group.snapshot_now().await.unwrap();
        let taken = || group.metrics().snapshot.map(|l| l.index);
        until("the snapshot", || taken() == Some(group.applied())).await;
    };
    write().await;
    crate::RpcTarget::cut_log(&*group, budget).await;
    let purged = || group.metrics().purged.map_or(0, |l| l.index);
    until("the log is cut", || purged() > 1).await;
    write().await;

    let raft = group.raft();
    let cut = || group.next_cut(&raft, budget).unwrap().1.through;
    let first = purged();
    let newer = first + 2;
    assert!(cut() > newer);
    for older in [first - 1, first] {
        let sent = [older, newer].map(|at| group.reopen.batcher.sending(GROUP, 2, at));
        sent.iter().for_each(|s| s.heard());
        assert_eq!(cut(), newer, "with one at {older}, cut through {first}");
    }
    engine.shutdown().await;
}

/// A hold's limit is in bytes: a held log is counted though another group's count has the turn,
/// kept from its first check on, and cut once it takes more than its limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_log_is_counted_ahead_of_its_turn_and_cut_at_its_limit() {
    let dir = tempfile::tempdir().unwrap();
    older_store(dir.path()).await;
    let engine = Engine::open(1, dir.path(), &KEY, Arc::new(Nowhere), Config::default()).unwrap();
    let turn = engine.counting.acquire().await.unwrap();
    engine.hold_log(GROUP, 1);
    let group = engine.start_group(GROUP, Rows).await.unwrap();
    until("it leads", || crate::RpcTarget::leads(&*group)).await;
    until("the log is counted", || {
        engine.log_bytes(GROUP).unwrap().is_some()
    })
    .await;
    assert_eq!(engine.state_bytes(GROUP).unwrap(), None, "waits its turn");
    for i in 0..200 {
        propose(&group, &format!("a={i}")).await;
    }
    let last = group.applied();
    (group.snapshot_through(last, Duration::from_secs(5)).await).unwrap();
    engine.db.drop_meta(GROUP, STATE_BYTES_META).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let read = |after| engine.applied_entries(GROUP, Some(after), usize::MAX);
    let held = |after| match read(after).unwrap() {
        crate::LogRead::Entries { entries, .. } => Some(entries.len()),
        crate::LogRead::Cut | crate::LogRead::Behind => None,
    };
    assert_eq!(held(1), Some(199 + 3), "all but the first entry");
    assert_eq!(group.status().holds_broken, 0);

    // As if the entries took more: less than the limit, then twice it.
    let size: LogBytesAt = engine.db.size_row(GROUP, LOG_BYTES_META).unwrap().unwrap();
    let grow = |mib: u64| {
        let bytes = mib << 20;
        let row = LogBytesAt { bytes, ..size };
        engine.db.put_meta(GROUP, LOG_BYTES_META, &row).unwrap();
    };
    grow(200);
    until("the check says what is kept", || {
        engine.backup_holds.kept(GROUP) > 50 << 20
    })
    .await;
    // The first entry is not held: its cut writes the true size again.
    until("the first entry is cut", || {
        engine.log_bytes(GROUP).unwrap() < Some(1 << 20)
    })
    .await;
    assert_eq!(held(1), Some(199 + 3));
    assert_eq!(group.status().holds_broken, 0);
    grow(512);
    until("the hold is broken", || held(1).is_none()).await;
    let reasons = group.holds_broken();
    assert_eq!(reasons, [("snapshot", 0), ("follower", 0), ("backup", 1)]);
    // The metrics tell of a cut a moment after it.
    let kept = || held(group.metrics().purged.unwrap().index);
    until("the cut is told", || kept().is_some()).await;
    let kept = kept().unwrap();
    assert!((95..=105).contains(&kept), "half of them: {kept}");
    drop(turn);
    engine.shutdown().await;
}

/// The node's checks go on while the count of a held log runs, and keep the log meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_checks_do_not_wait_for_the_count_of_a_held_log() {
    let dir = tempfile::tempdir().unwrap();
    older_store(dir.path()).await;
    let held = HeldCount::at(dir.path());
    let engine = Engine::open(1, dir.path(), &KEY, Arc::new(Nowhere), Config::default()).unwrap();
    let turn = engine.counting.acquire().await.unwrap();
    engine.hold_log(GROUP, 1);
    let _group = engine.start_group(GROUP, Rows).await.unwrap();
    until("the count runs", || {
        crate::testing::build_waiting(dir.path(), GROUP)
    })
    .await;
    engine.backup_holds.note(GROUP, 1);
    until("another check says what is kept", || {
        engine.backup_holds.kept(GROUP) == 0
    })
    .await;
    assert_eq!(engine.log_bytes(GROUP).unwrap(), None);
    drop(held);
    until("the log is counted", || {
        engine.log_bytes(GROUP).unwrap().is_some()
    })
    .await;
    let read = engine.applied_entries(GROUP, Some(1), usize::MAX).unwrap();
    assert!(matches!(read, crate::LogRead::Entries { entries, .. } if !entries.is_empty()));
    drop(turn);
    engine.shutdown().await;
}

/// While a size is being counted, a replica snapshots by its entries: no log grows without a
/// bound. Then a follower does when its log's size asks for it, and a leader waits for a long log.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replica_snapshots_by_its_entries_alone_only_while_a_size_is_counted() {
    for (counting, follows) in [(true, true), (true, false), (false, true), (false, false)] {
        let dir = tempfile::tempdir().unwrap();
        older_store(dir.path()).await;
        let held = counting.then(|| HeldCount::at(dir.path()));
        let (engine, group) = engine(dir.path()).await;
        if !counting {
            until("the sizes are counted", || both_known(&engine)).await;
        }
        propose(&group, "b=two").await;
        let snapshot = || group.metrics().snapshot;
        assert_eq!(snapshot(), None);
        group
            .state
            .flags
            .led_elsewhere
            .store(follows, Ordering::Release);
        let due = |budget| crate::RpcTarget::snapshot_if_due(&*group, 1, u64::MAX, budget);
        due(LogBudget::default()).await;
        if counting {
            until("the snapshot", || snapshot().is_some()).await;
        } else {
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!(snapshot(), None);
        }
        if !counting && !follows {
            due(NO_LOG).await;
            until("the leader's, its log long enough", || snapshot().is_some()).await;
        }
        drop(held);
        engine.shutdown().await;
    }
}

/// A group removed as a count of its log is about to write: no row of it is left.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_group_removed_during_a_count_leaves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    older_store(dir.path()).await;
    crate::testing::hold_build(dir.path(), GROUP, crate::testing::BuildPoint::Count);
    let (engine, group) = engine(dir.path()).await;
    until("the count is held", || {
        crate::testing::build_waiting(dir.path(), GROUP)
    })
    .await;
    crate::RpcTarget::shutdown(&*group).await;
    // The engine's own count ends here, as its group is closed: the one below is the only one.
    crate::testing::release_build(dir.path(), GROUP);
    let entries = engine.db.summary().unwrap().groups[&GROUP].log_entries;
    let (asked, removal) = (Cell::new(0), RefCell::new(None));
    let counting = group.reopen.log.clone();
    counting
        .count(&|| {
            asked.set(asked.get() + 1);
            if asked.get() > entries && removal.borrow().is_none() {
                // Under the lock, all rows read: the removal has to wait for the write.
                let group = Arc::clone(&group);
                let run = std::thread::spawn(move || crate::RpcTarget::drop_data(&*group));
                let _early = (0..20).any(|_| {
                    std::thread::sleep(Duration::from_millis(10));
                    run.is_finished()
                });
                *removal.borrow_mut() = Some(run);
            }
            false
        })
        .unwrap();
    let run = removal.into_inner().expect("the removal ran");
    run.join().unwrap().unwrap();
    assert_eq!(engine.db.log_bytes(GROUP).unwrap(), None);
    assert!(!engine.db.summary().unwrap().groups.contains_key(&GROUP));
}

/// An engine that stops during a count does not wait for the rest of it, and keeps none of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_stopped_during_a_count_lets_the_store_go() {
    let dir = tempfile::tempdir().unwrap();
    older_store(dir.path()).await;
    crate::testing::hold_build(dir.path(), GROUP, crate::testing::BuildPoint::Count);
    let (engine, group) = engine(dir.path()).await;
    until("the count is held", || {
        crate::testing::build_waiting(dir.path(), GROUP)
    })
    .await;
    engine.shutdown().await;
    drop((engine, group));
    crate::testing::release_build(dir.path(), GROUP);
    let db = reopen(dir.path()).await;
    assert_eq!(db.state_bytes(GROUP).unwrap(), None);
    assert_eq!(db.log_bytes(GROUP).unwrap(), None);
}

/// A snapshot record that does not read says nothing about when the next one is due.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_snapshot_record_makes_no_snapshot_due() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, group) = engine(dir.path()).await;
    propose(&group, "a=one").await;
    crate::testing::hold_build(dir.path(), GROUP, crate::testing::BuildPoint::Read);
    let building = || crate::testing::build_waiting(dir.path(), GROUP);
    engine.db.put_meta(GROUP, "snapshot", &"none").unwrap();
    crate::RpcTarget::snapshot_if_due(&*group, 1, 1, NO_LOG).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let built = building();
    engine.db.drop_meta(GROUP, "snapshot").unwrap();
    crate::RpcTarget::snapshot_if_due(&*group, 1, 1, NO_LOG).await;
    until("a build starts", building).await;
    // Let go before the assert: a held build would keep a failed test from ending.
    crate::testing::release_build(dir.path(), GROUP);
    engine.shutdown().await;
    assert!(!built);
}

/// A seal for a follower moves the record and not openraft's view, which the log is cut to: the
/// cadence counts from the older of the two.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_seal_for_a_follower_does_not_put_off_the_next_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, group) = engine(dir.path()).await;
    propose(&group, "a=one").await;
    group
        .snapshot_through(group.applied(), Duration::from_secs(5))
        .await
        .unwrap();
    let file = engine.snapshot_file(GROUP).unwrap().unwrap().2;
    std::fs::remove_file(&file).unwrap();
    for i in 0..120 {
        propose(&group, &format!("a={i}")).await;
    }
    let mut sm = StateMachine::reopened(
        GROUP,
        Arc::clone(&engine.db),
        group.state().clone(),
        Arc::clone(&group.shared),
        Arc::new(watch::channel(0).0),
    );
    let snapshot = sm.get_current_snapshot().await.unwrap().unwrap();
    let SnapshotData::Pending(pending) = snapshot.snapshot else {
        panic!("the file is gone");
    };
    pending.seal().await.unwrap();
    let sealed = engine.snapshot_file(GROUP).unwrap().unwrap().0;
    assert_eq!(sealed, group.applied());

    crate::RpcTarget::snapshot_if_due(&*group, 100, u64::MAX, NO_LOG).await;
    until("openraft knows a snapshot as new", || {
        let known = group.raft().metrics().borrow_watched().snapshot;
        known.is_some_and(|l| l.index >= sealed)
    })
    .await;
    engine.shutdown().await;
}
