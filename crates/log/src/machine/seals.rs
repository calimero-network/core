//! A snapshot whose file is gone, asked for by a follower: what the network does with it, and
//! how many files a node seals at once.

use std::path::Path;
use std::sync::atomic::AtomicUsize;
use std::sync::Mutex;
use std::time::Duration;

use openraft::error::{ReplicationClosed, StreamingError};
use openraft::impls::leader_id_adv::LeaderId as CommittedLeaderId;
use openraft::network::RPCOption;
use openraft::raft::StreamAppendError;
use openraft::RaftNetworkV2;

use super::*;
use crate::leases::MAX_SEALS;
use crate::network::{BoxFuture, Connection, RpcRequest, RpcResponse, Transport};
use crate::testing::{build_waiting, hold_build, release_build, BuildPoint};
use crate::types::{NodeId, Vote};

/// A follower's answer, until it is asked.
type Answer = Arc<Mutex<Option<Result<RpcResponse, String>>>>;

struct Nothing;

impl Machine for Nothing {
    fn apply(&mut self, _index: u64, _command: &[u8], _state: &mut StateTx<'_>) -> Vec<u8> {
        Vec::new()
    }

    fn restore(&mut self, _data: &[u8]) -> eyre::Result<()> {
        Ok(())
    }
}

/// Its state is one row, the last command.
struct Row;

impl Machine for Row {
    fn apply(&mut self, _index: u64, command: &[u8], state: &mut StateTx<'_>) -> Vec<u8> {
        state.put(b"k".to_vec(), command.to_vec());
        Vec::new()
    }

    fn restore(&mut self, _data: &[u8]) -> eyre::Result<()> {
        Ok(())
    }
}

/// A follower that is asked once.
struct Answers(Answer);

impl Transport for Answers {
    fn send(
        &self,
        _target: NodeId,
        _addr: String,
        _group: GroupId,
        _request: RpcRequest,
    ) -> BoxFuture<Result<RpcResponse, String>> {
        let answer = self.0.lock().unwrap().take().unwrap();
        Box::pin(async { answer })
    }
}

/// Group `group` of `db`, its snapshot recorded and the file gone.
async fn without_file(db: &Arc<Db>, group: GroupId) -> StateMachine<Nothing> {
    let applied = Arc::new(watch::channel(0).0);
    let mut sm = StateMachine::open(group, Arc::clone(db), Nothing, applied).unwrap();
    let built = sm.build().unwrap().snapshot.file();
    std::fs::remove_file(&built.path).unwrap();
    sm
}

fn files(dir: &Path) -> usize {
    std::fs::read_dir(dir.join("snapshots")).unwrap().count()
}

/// Send `sm`'s snapshot to a follower that gives `answer`: the vote it ends with.
async fn send(
    sm: &mut StateMachine<Nothing>,
    answer: Result<RpcResponse, String>,
) -> Result<Vote, StreamingError<TypeConfig>> {
    send_to(sm, Arc::new(Mutex::new(Some(answer)))).await
}

async fn send_to(
    sm: &mut StateMachine<Nothing>,
    answer: Answer,
) -> Result<Vote, StreamingError<TypeConfig>> {
    let snapshot = sm.get_current_snapshot().await.unwrap().unwrap();
    let mut to = Connection::to(Arc::new(Answers(answer)));
    let never = std::future::pending::<ReplicationClosed>();
    let option = RPCOption::new(Duration::from_secs(5));
    to.full_snapshot(Vote::new(1, 1), snapshot, never, option)
        .await
        .map(|r| r.vote)
}

#[tokio::test]
async fn a_file_is_sealed_only_for_a_follower_that_answers_and_follows() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[3; 32]).unwrap();
    let mut sm = without_file(&db, 1).await;

    let down = send(&mut sm, Err("down".to_owned())).await;
    assert!(
        matches!(down, Err(StreamingError::Unreachable(_))),
        "{down:?}"
    );
    let later = Vote::new(2, 3);
    let refusal = RpcResponse::Append(Err(StreamAppendError::HigherVote(later)));
    assert_eq!(send(&mut sm, Ok(refusal)).await.unwrap(), later);
    assert_eq!(files(dir.path()), 0);

    // Sealed: openraft asks again at once, for the file.
    let sealed = send(&mut sm, Ok(RpcResponse::Append(Ok(None)))).await;
    assert!(
        matches!(sealed, Err(StreamingError::Timeout(_))),
        "{sealed:?}"
    );
    let now = sm.get_current_snapshot().await.unwrap().unwrap();
    assert!(now.snapshot.file().path.exists());
}

#[tokio::test]
async fn a_seal_that_fails_backs_off_and_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[3; 32]).unwrap();
    let mut sm = without_file(&db, 1).await;
    sm.state.flags.removed.store(true, Ordering::Release);
    let failed = send(&mut sm, Ok(RpcResponse::Append(Ok(None)))).await;
    assert!(
        matches!(failed, Err(StreamingError::Unreachable(_))),
        "{failed:?}"
    );
    assert_eq!(files(dir.path()), 0);
}

/// A full disk, say: every try is a whole build that fails.
#[tokio::test(start_paused = true)]
async fn failed_seals_are_tried_ever_less_often_until_one_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[3; 32]).unwrap();
    let mut sm = without_file(&db, 1).await;
    let follows = || Arc::new(Mutex::new(Some(Ok(RpcResponse::Append(Ok(None))))));
    let step = Duration::from_millis(200);
    sm.state.flags.removed.store(true, Ordering::Release);
    let mut tries = 0;
    for _ in 0..300 {
        let answer = follows();
        let failed = send_to(&mut sm, Arc::clone(&answer)).await;
        assert!(matches!(failed, Err(StreamingError::Unreachable(_))));
        tries += u32::from(answer.lock().unwrap().is_none());
        tokio::time::advance(step).await;
    }
    // Within a minute: at 0, 1, 3, 7, 15 and 31 s.
    assert_eq!(tries, 6);

    sm.state.flags.removed.store(false, Ordering::Release);
    tokio::time::advance(Duration::from_secs(60)).await;
    let sealed = send_to(&mut sm, follows()).await;
    assert!(matches!(sealed, Err(StreamingError::Timeout(_))));
    assert!(!sm.state.flags.seal_retry.waits());
    assert_eq!(files(dir.path()), 1);
}

/// The log after a transfer's file is kept for two budgets: an old one leaves it too little.
#[tokio::test(start_paused = true)]
async fn followers_are_sent_one_new_file_in_place_of_an_old_one() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[3; 32]).unwrap();
    let applied = Arc::new(watch::channel(0).0);
    let sm = StateMachine::open(1, Arc::clone(&db), Nothing, applied).unwrap();
    let id = CommittedLeaderId {
        term: 1,
        node_id: 1,
    };
    let entry = |index| Entry {
        log_id: LogId::new(id, index),
        payload: EntryPayload::Blank,
    };
    let fresh_from = |at| sm.state.flags.fresh_from.set(at, Duration::ZERO);
    sm.clone().apply_entries(vec![entry(1)]).await.unwrap();
    drop(sm.clone().build().unwrap());
    let sent = |s: Snapshot| match s.snapshot {
        SnapshotData::File(_) => index_of(&s.meta),
        SnapshotData::Pending(_) => 0,
    };
    let mut ask = sm.clone();
    fresh_from(1);
    assert_eq!(sent(ask.get_current_snapshot().await.unwrap().unwrap()), 1);

    sm.clone()
        .apply_entries(vec![entry(2), entry(3)])
        .await
        .unwrap();
    fresh_from(2);
    // No seal succeeds: the old file is sent.
    sm.state.flags.removed.store(true, Ordering::Release);
    let follows = || Ok(RpcResponse::Append(Ok(None)));
    let failed = send(&mut ask, follows()).await;
    assert!(matches!(failed, Err(StreamingError::Unreachable(_))));
    assert_eq!(sent(ask.get_current_snapshot().await.unwrap().unwrap()), 1);
    sm.state.flags.removed.store(false, Ordering::Release);
    sm.state.flags.seal_retry.note(false);

    let mut both = Vec::new();
    for _ in 0..2 {
        let snapshot = ask.get_current_snapshot().await.unwrap().unwrap();
        let SnapshotData::Pending(pending) = snapshot.snapshot else {
            panic!("an old file is sent");
        };
        both.push(pending.seal());
    }
    hold_build(dir.path(), 1, BuildPoint::Record);
    let sealed = tokio::spawn(futures_util::future::join_all(both));
    while !build_waiting(dir.path(), 1) {
        // The paused clock stands while a file is written.
        tokio::task::yield_now().await;
    }
    // Writes outrun the seal: the file it makes is sent all the same.
    sm.clone().apply_entries(vec![entry(4)]).await.unwrap();
    fresh_from(4);
    release_build(dir.path(), 1);
    assert!(sealed.await.unwrap().iter().all(Result::is_ok));
    assert_eq!(sent(ask.get_current_snapshot().await.unwrap().unwrap()), 3);
    assert_eq!(files(dir.path()), 1);
}

/// The transfer that asked for it was given up on: the next one sends the file all the same.
#[tokio::test(start_paused = true)]
async fn a_file_whose_transfer_ended_while_it_was_sealed_is_sent_to_the_next() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[3; 32]).unwrap();
    let mut sm = without_file(&db, 1).await;
    let snapshot = sm.get_current_snapshot().await.unwrap().unwrap();
    let SnapshotData::Pending(pending) = snapshot.snapshot else {
        panic!("the file is gone");
    };
    hold_build(dir.path(), 1, BuildPoint::Record);
    let seal = tokio::spawn(pending.seal());
    while !build_waiting(dir.path(), 1) {
        // The paused clock stands while a file is written.
        tokio::task::yield_now().await;
    }
    seal.abort();
    assert!(seal.await.unwrap_err().is_cancelled());
    // Writes outran the seal.
    sm.state.flags.fresh_from.set(u64::MAX, Duration::ZERO);
    release_build(dir.path(), 1);
    drop(sm.state.flags.sealing.lock().await);
    assert_eq!(files(dir.path()), 1);
    let next = sm.get_current_snapshot().await.unwrap().unwrap();
    assert!(matches!(next.snapshot, SnapshotData::File(_)));
}

/// A new file takes the disk space the log needs only where there is no old one to send.
#[tokio::test]
async fn an_old_file_is_sent_while_a_new_one_leaves_the_log_no_room() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[3; 32]).unwrap();
    let applied = Arc::new(watch::channel(0).0);
    let mut sm = StateMachine::open(1, Arc::clone(&db), Row, applied).unwrap();
    let write = |index, command: Vec<u8>| Entry {
        log_id: LogId::new(
            CommittedLeaderId {
                term: 1,
                node_id: 1,
            },
            index,
        ),
        payload: EntryPayload::Normal(Bytes(command)),
    };
    sm.apply_entries(vec![write(1, vec![1; 8])]).await.unwrap();
    let file = sm.build().unwrap().snapshot.file().path.clone();
    let file = std::fs::metadata(&*file).unwrap().len();
    let state = || db.state_bytes(1).unwrap().unwrap();
    sm.state.flags.fresh_from.set(u64::MAX, Duration::ZERO);
    let sends_old = async |sm: &StateMachine<Row>, free| {
        *db.free.lock().unwrap() = Some(free);
        let sent = sm.clone().get_current_snapshot().await.unwrap().unwrap();
        matches!(sent.snapshot, SnapshotData::File(_))
    };
    assert!(0 < state() && state() < file);
    let enough = file + SEAL_RESERVE_BYTES;
    assert!(sends_old(&sm, Ok(enough - 1)).await);
    assert!(!sends_old(&sm, Ok(enough)).await);
    assert!(!sends_old(&sm, Err(std::io::Error::other("unknown"))).await);
    // The state outgrows the old file.
    sm.apply_entries(vec![write(2, vec![2; 4096])])
        .await
        .unwrap();
    assert!(state() > file);
    let enough = state() + SEAL_RESERVE_BYTES;
    assert!(sends_old(&sm, Ok(enough - 1)).await);
    assert!(!sends_old(&sm, Ok(enough)).await);
}

/// A seal of `sm`'s missing file that runs `build` for it.
fn seal_with(
    sm: &StateMachine<Nothing>,
    build: impl FnOnce() -> eyre::Result<()> + Send + 'static,
) -> impl std::future::Future<Output = eyre::Result<()>> {
    let pending = Pending {
        state: sm.state.clone(),
        through: 0,
        build: Box::new(build),
    };
    pending.seal()
}

/// They passed the first look at the wait before any of them had failed.
#[tokio::test]
async fn seals_that_wait_for_a_place_do_not_each_repeat_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[3; 32]).unwrap();
    let sm = without_file(&db, 1).await;
    let builds = Arc::new(AtomicUsize::new(0));
    let seals = [(); 3].map(|()| {
        let builds = Arc::clone(&builds);
        seal_with(&sm, move || {
            let _before = builds.fetch_add(1, Ordering::Relaxed);
            eyre::bail!("disk full")
        })
    });
    let all = Arc::clone(&db.seals).acquire_many_owned(MAX_SEALS as u32);
    let mut busy = all.await.unwrap();
    let one = busy.split(1).unwrap();
    let seals = futures_util::future::join_all(seals);
    let (sealed, ()) = futures_util::future::join(seals, async { drop(one) }).await;
    assert!(sealed.iter().all(Result::is_err));
    assert_eq!(builds.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_seal_that_panics_backs_off_until_a_build_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[3; 32]).unwrap();
    let mut sm = without_file(&db, 1).await;
    let failed = seal_with(&sm, || panic!("a bad row")).await;
    assert!(failed.is_err());
    assert!(sm.state.flags.seal_retry.waits());

    // A backup's build, or the cadence's.
    let mut builder = sm.get_snapshot_builder().await;
    let _built = builder.build_snapshot().await.unwrap();
    assert!(!sm.state.flags.seal_retry.waits());
}

#[tokio::test]
async fn a_seal_that_waits_for_a_place_takes_the_file_a_backup_sealed() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[3; 32]).unwrap();
    let mut sm = without_file(&db, 1).await;
    let snapshot = sm.get_current_snapshot().await.unwrap().unwrap();
    let SnapshotData::Pending(pending) = snapshot.snapshot else {
        panic!("the file is gone");
    };
    let all = Arc::clone(&db.seals).acquire_many_owned(MAX_SEALS as u32);
    let _busy = all.await.unwrap();
    let seal = tokio::spawn(pending.seal());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!seal.is_finished());
    let _backup = sm.clone().file_through(0).await.unwrap();
    let sealed = tokio::time::timeout(Duration::from_secs(2), seal).await;
    sealed.expect("it waits on for a place").unwrap().unwrap();
    assert_eq!(files(dir.path()), 1);
}

/// Led by another node: a snapshot is a point, a file lives as long as its readers, and one
/// kept from before (an earlier release's) goes.
#[tokio::test]
async fn a_replica_led_elsewhere_keeps_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[3; 32]).unwrap();
    let applied = Arc::new(watch::channel(0).0);
    let mut sm = StateMachine::open(1, Arc::clone(&db), Nothing, applied).unwrap();
    drop(sm.build().unwrap());
    assert_eq!(files(dir.path()), 1);
    let entry = |index| Entry {
        log_id: LogId::new(
            CommittedLeaderId {
                term: 1,
                node_id: 1,
            },
            index,
        ),
        payload: EntryPayload::Blank,
    };
    sm.apply_entries(vec![entry(1)]).await.unwrap();
    // A record that does not read leaves the replica as it was: its file goes at the next check.
    let record: SnapshotRecord = db.get_meta(1, "snapshot").unwrap().unwrap();
    db.put_meta(1, "snapshot", &0).unwrap();
    assert!(follow_leader(&sm.state, true).is_err());
    assert!(!sm.state.flags.led_elsewhere.load(Ordering::Acquire));
    db.put_meta(1, "snapshot", &record).unwrap();
    let sealed = &sm.state.flags.fresh_from;
    sealed.sealed(1);
    follow_leader(&sm.state, true).unwrap();
    assert_eq!((files(dir.path()), sealed.last_sealed()), (0, None));

    let point = sm.get_snapshot_builder().await.build_snapshot().await;
    assert_eq!(point.unwrap().meta.last_log_id.unwrap().index, 1);
    assert_eq!(files(dir.path()), 0);
    let now = sm.get_current_snapshot().await.unwrap().unwrap();
    assert_eq!(now.meta.last_log_id.unwrap().index, 1);
    assert!(matches!(now.snapshot, SnapshotData::Pending(_)));

    let sealed = sm.clone().file_through(1).await.unwrap();
    let (at, file) = (sealed.index, sealed.file);
    assert_eq!((at, files(dir.path())), (1, 1));
    // A point no newer takes nothing from the reader.
    let point = sm.get_snapshot_builder().await.build_snapshot().await;
    drop(point.unwrap());
    let still = current_snapshot_file(&db, 1).unwrap().unwrap().2;
    assert_eq!(*still, *file);
    drop(still);
    drop(file);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(files(dir.path()), 0);

    // A seal that fails is an error, never the file there is.
    follow_leader(&sm.state, false).unwrap();
    let _kept = sm.build().unwrap();
    sm.apply_entries(vec![entry(2)]).await.unwrap();
    sm.state.flags.removed.store(true, Ordering::Release);
    assert!(sm.clone().file_through(2).await.is_err());
}

/// openraft hears of a file a backup sealed without a second one written, and may then cut the
/// log up to it; with nothing sealed since, it gets a new one.
#[tokio::test]
async fn openraft_takes_the_file_a_backup_sealed() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[3; 32]).unwrap();
    let applied = Arc::new(watch::channel(0).0);
    let mut sm = StateMachine::open(1, Arc::clone(&db), Nothing, applied).unwrap();
    let id = CommittedLeaderId {
        term: 1,
        node_id: 1,
    };
    let entry = |index| Entry {
        log_id: LogId::new(id, index),
        payload: EntryPayload::Blank,
    };
    sm.apply_entries(vec![entry(1)]).await.unwrap();
    let backup = sm.clone().file_through(1).await.unwrap();
    sm.apply_entries(vec![entry(2)]).await.unwrap();
    let mut told = Vec::new();
    for _ in 0..2 {
        let built = sm.get_snapshot_builder().await.build_snapshot().await;
        told.push(built.unwrap());
    }
    let at = |s: &Snapshot| s.meta.last_log_id.unwrap().index;
    assert_eq!((at(&told[0]), at(&told[1])), (1, 2));
    assert_eq!(told.remove(0).snapshot.file().id, backup.id);
}

/// A new leader that has not noted yet that it leads: the file a follower waits for stays.
#[tokio::test]
async fn a_file_sealed_for_a_follower_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[3; 32]).unwrap();
    let applied = Arc::new(watch::channel(0).0);
    let mut sm = StateMachine::open(1, Arc::clone(&db), Nothing, applied).unwrap();
    follow_leader(&sm.state, true).unwrap();
    let point = sm.get_snapshot_builder().await.build_snapshot().await;
    let SnapshotData::Pending(pending) = point.unwrap().snapshot else {
        panic!("a point has no file");
    };
    pending.seal().await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(files(dir.path()), 1);
}

/// While an install or a build records a snapshot, the check goes on to the other groups.
#[test]
fn a_check_does_not_wait_for_a_snapshot_being_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[3; 32]).unwrap();
    let applied = Arc::new(watch::channel(0).0);
    let sm = StateMachine::open(1, db, Nothing, applied).unwrap();
    let held = sm.state.lock_snapshot_record();
    let (done, checked) = std::sync::mpsc::channel();
    let state = sm.state.clone();
    let check = std::thread::spawn(move || {
        follow_leader(&state, true).unwrap();
        done.send(()).unwrap();
    });
    let waited = checked.recv_timeout(Duration::from_secs(5));
    waited.expect("the check waits for the record");
    assert!(!sm.state.flags.led_elsewhere.load(Ordering::Acquire));
    check.join().unwrap();
    drop(held);
    follow_leader(&sm.state, true).unwrap();
    assert!(sm.state.flags.led_elsewhere.load(Ordering::Acquire));
}

/// A backup's build, or the cadence's, waits for no other group.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_build_does_not_wait_behind_the_seals_of_other_groups() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[3; 32]).unwrap();
    let busy = 1..=MAX_SEALS as GroupId;
    let last = MAX_SEALS as GroupId + 1;
    let mut seals = Vec::new();
    let mut machines = Vec::new();
    for group in 1..=last {
        let mut sm = without_file(&db, group).await;
        if busy.contains(&group) {
            hold_build(dir.path(), group, BuildPoint::Read);
        }
        let snapshot = sm.get_current_snapshot().await.unwrap().unwrap();
        let SnapshotData::Pending(pending) = snapshot.snapshot else {
            panic!("the file is gone");
        };
        seals.push(tokio::spawn(pending.seal()));
        while busy.contains(&group) && !build_waiting(dir.path(), group) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        machines.push(sm);
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut builder = machines.pop().unwrap().get_snapshot_builder().await;
    let built = tokio::time::timeout(Duration::from_secs(2), builder.build_snapshot()).await;
    for group in busy {
        release_build(dir.path(), group);
    }
    assert!(built.is_ok(), "the build waited");
    for seal in seals {
        seal.await.unwrap().unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_seals_a_few_files_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[3; 32]).unwrap();
    let groups = 1..=MAX_SEALS as GroupId + 2;
    let mut seals = Vec::new();
    for group in groups.clone() {
        let mut sm = without_file(&db, group).await;
        hold_build(dir.path(), group, BuildPoint::Read);
        let snapshot = sm.get_current_snapshot().await.unwrap().unwrap();
        let SnapshotData::Pending(pending) = snapshot.snapshot else {
            panic!("the file is gone");
        };
        seals.push(tokio::spawn(pending.seal()));
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let sealing = groups
        .clone()
        .filter(|g| build_waiting(dir.path(), *g))
        .count();
    for group in groups.clone() {
        release_build(dir.path(), group);
    }
    assert_eq!(sealing, MAX_SEALS);
    for seal in seals {
        seal.await.unwrap().unwrap();
    }
    assert_eq!(files(dir.path()), groups.count());
}

/// A backup is of the state the group holds now: not the file of a copy from before a start or an
/// install, though that is at the same entry.
#[tokio::test]
async fn a_file_of_another_copy_of_the_state_is_sealed_again() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[3; 32]).unwrap();
    let open = || {
        let applied = Arc::new(watch::channel(0).0);
        StateMachine::open(1, Arc::clone(&db), Nothing, applied).unwrap()
    };
    let copy = |sm: &StateMachine<Nothing>| Some(sm.state.flags.copy.load(Ordering::Acquire));
    let mut sm = open();
    let id = CommittedLeaderId {
        term: 1,
        node_id: 1,
    };
    let entry = Entry {
        log_id: LogId::new(id, 1),
        payload: EntryPayload::Blank,
    };
    sm.apply_entries(vec![entry]).await.unwrap();
    let first = sm.clone().file_through(1).await.unwrap();
    let again = sm.clone().file_through(1).await.unwrap();
    assert_eq!((&again.id, again.copy), (&first.id, copy(&sm)));

    let started = open();
    let after = started.clone().file_through(1).await.unwrap();
    assert_ne!(after.id, first.id);
    assert_eq!((after.index, after.copy), (1, copy(&started)));
    assert_ne!(after.copy, first.copy);
    let again = started.clone().file_through(1).await.unwrap();
    assert_eq!(again.id, after.id);
}
