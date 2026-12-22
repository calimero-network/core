//! A snapshot whose file is gone, asked for by a follower: what the network does with it, and
//! how many files a node seals at once.

use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use openraft::error::{ReplicationClosed, StreamingError};
use openraft::network::RPCOption;
use openraft::raft::StreamAppendError;
use openraft::RaftNetworkV2;

use super::*;
use crate::leases::MAX_SEALS;
use crate::network::{BoxFuture, Connection, RpcRequest, RpcResponse, Transport};
use crate::testing::{build_waiting, hold_build, release_build, BuildPoint};
use crate::types::{NodeId, Vote};

struct Nothing;

impl Machine for Nothing {
    fn apply(&mut self, _index: u64, _command: &[u8], _state: &mut StateTx<'_>) -> Vec<u8> {
        Vec::new()
    }

    fn restore(&mut self, _data: &[u8]) -> eyre::Result<()> {
        Ok(())
    }
}

/// A follower that answers every message alike, once.
struct Answers(Mutex<Option<Result<RpcResponse, String>>>);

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
    let snapshot = sm.get_current_snapshot().await.unwrap().unwrap();
    let mut to = Connection::to(Arc::new(Answers(Mutex::new(Some(answer)))));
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
