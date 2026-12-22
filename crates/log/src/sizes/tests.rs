//! Each size is compared with a scan of the rows it counts, after everything that changes them.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use openraft::impls::leader_id_adv::LeaderId as CommittedLeaderId;
use openraft::storage::{IOFlushed, RaftLogStorage, RaftStateMachine};
use openraft::{EntryPayload, RaftSnapshotBuilder};
use tokio::sync::watch;

use super::*;
use crate::machine::{replace_state, replace_state_rows, PortableRow, StateMachine};
use crate::store::LogStore;
use crate::types::{Bytes, Entry, LogId};
use crate::{BoxFuture, Config, Engine, Machine, NodeId, Proposal, RpcRequest, RpcResponse};
use crate::{StateTx, Transport};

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
    let leader = CommittedLeaderId {
        term: 1,
        node_id: 1,
    };
    LogId::new(leader, index)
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

    let db = Db::open(to.path(), &KEY).unwrap();
    let mut follower = open_state(&db, Rows);
    apply(&mut follower, 1, &["gone=with the install"]).await;
    let (id, path) = (
        snapshot.snapshot.id.clone(),
        to.path().join("snapshots/g7-recv-1.snap"),
    );
    std::fs::copy(&snapshot.snapshot.path, &path).unwrap();
    let received = crate::machine::SnapshotFile { id, path };
    follower
        .install_snapshot(&snapshot.meta, received)
        .await
        .unwrap();
    let installed = assert_state_counted(&db);
    assert_eq!(Some(installed), leader.state_bytes(GROUP).unwrap());
    apply(&mut follower, 4, &["d=four", "a"]).await;
    assert_state_counted(&db);

    let (state, shared) = (follower.state(), follower.shared());
    let file = &snapshot.snapshot;
    let _rows = replace_state(&state, &shared, GROUP, &file.id, &file.path).unwrap();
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
        let mut other = LogStore::open(GROUP + 1, Arc::clone(&db)).unwrap();
        append(&mut other, 1..=3).await;
        let mut log = LogStore::open(GROUP, Arc::clone(&db)).unwrap();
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
    let mut log = LogStore::open(GROUP, Arc::clone(&db)).unwrap();
    append(&mut log, 13..=14).await;
    assert_log_counted(&db);
    log.truncate_after(None).await.unwrap();
    assert_eq!(assert_log_counted(&db), 0);
}

/// A purge records how far it goes, then deletes: a crash between the two leaves the entries,
/// and the size still counts them until the next purge.
#[tokio::test]
async fn a_purge_cut_short_leaves_a_size_that_matches_the_entries_left() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = Db::open(dir.path(), &KEY).unwrap();
        let mut log = LogStore::open(GROUP, Arc::clone(&db)).unwrap();
        append(&mut log, 1..=10).await;
        db.put_meta(GROUP, "purged", &log_id(6)).unwrap();
    }
    let db = reopen(dir.path()).await;
    let mut log = LogStore::open(GROUP, Arc::clone(&db)).unwrap();
    let before = assert_log_counted(&db);
    log.purge(log_id(8)).await.unwrap();
    assert!(assert_log_counted(&db) < before);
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
    let mut log = LogStore::open(GROUP, Arc::clone(&db)).unwrap();
    append(&mut log, 1..=10).await;
    forget_sizes(&db);

    let mut log = LogStore::open(GROUP, Arc::clone(&db)).unwrap();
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
    let mut log = LogStore::open(GROUP, Arc::clone(&db)).unwrap();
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
    let engine = Engine::open(1, dir, &KEY, Arc::new(Nowhere), Config::default()).unwrap();
    let group = engine.start_group(GROUP, Rows).await.unwrap();
    let voters = BTreeMap::from([(1, "node-1".to_owned())]);
    group.initialize(voters).await.unwrap();
    (engine, group)
}

/// Through the engine: a node upgraded in place knows its groups' sizes soon after it starts,
/// and the snapshot cadence judges by the state's size, not its file's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upgraded_node_counts_its_groups_and_the_cadence_reads_the_count() {
    let dir = tempfile::tempdir().unwrap();
    let (first, group) = engine(dir.path()).await;
    let wrote = group
        .propose(
            |_, _| Proposal::Append(b"a=one".to_vec()),
            crate::testing::soon(),
        )
        .await
        .unwrap();
    group
        .snapshot_through(wrote.index, Duration::from_secs(10))
        .await
        .unwrap();
    first.shutdown().await;
    drop((first, group));
    let db = reopen(dir.path()).await;
    forget_sizes(&db);
    drop(db);

    let (engine, _group) = engine(dir.path()).await;
    let counted = async {
        loop {
            let sizes = (engine.state_bytes(GROUP), engine.log_bytes(GROUP));
            if let (Ok(Some(state)), Ok(Some(_))) = sizes {
                return state;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let state = tokio::time::timeout(Duration::from_secs(10), counted)
        .await
        .expect("the sizes were never counted");
    // Stopped, so nothing changes between a size and its scan.
    engine.shutdown().await;
    assert_state_counted(&engine.db);
    assert_log_counted(&engine.db);

    let (at, _, file) = engine.snapshot_file(GROUP).unwrap().unwrap();
    assert_eq!(crate::last_snapshot(&engine.db, GROUP), (at, state));
    forget_sizes(&engine.db);
    let file = std::fs::metadata(file).unwrap().len();
    assert_eq!(crate::last_snapshot(&engine.db, GROUP), (at, file));
}
