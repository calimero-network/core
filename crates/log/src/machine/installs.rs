//! What a leader does while a follower installs the snapshot it was sent whole.

use std::sync::Mutex;
use std::time::Duration;

use openraft::error::{ReplicationClosed, StreamingError};
use openraft::impls::leader_id_adv::LeaderId;
use openraft::network::RPCOption;
use openraft::raft::{SnapshotResponse, StreamAppendError};
use openraft::RaftNetworkV2;
use tokio::time::Instant;

use super::*;
use crate::network::{BoxFuture, Connection, RpcRequest, RpcResponse, Transport};
use crate::types::{NodeId, Vote};

const TTL: Duration = Duration::from_secs(10);

type Reply = Result<RpcResponse, String>;

/// A follower: its answer to a piece of the snapshot, to whether it is there and to whether it
/// installed the snapshot, each by the time since the piece arrived; `None` never comes.
struct Follower {
    piece: fn(Duration) -> Option<Reply>,
    there: fn(Duration) -> Option<Reply>,
    installed: fn(Duration) -> Option<Reply>,
    began: Mutex<Option<Instant>>,
    pieces: Mutex<usize>,
}

impl Transport for Follower {
    fn send(
        &self,
        _target: NodeId,
        _addr: String,
        _group: GroupId,
        request: RpcRequest,
    ) -> BoxFuture<Reply> {
        let answer = match request {
            RpcRequest::Snapshot(_) => {
                *self.pieces.lock().unwrap() += 1;
                self.piece
            }
            RpcRequest::Append(_) => self.installed,
            RpcRequest::Alive(_) => self.there,
            other => panic!("{other:?}"),
        };
        let began = *self.began.lock().unwrap().get_or_insert_with(Instant::now);
        Box::pin(async move {
            loop {
                if let Some(answer) = answer(began.elapsed()) {
                    return answer;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
    }
}

/// The snapshot's last entry.
fn covered() -> LogId {
    let leader = LeaderId {
        term: 1,
        node_id: 1,
    };
    LogId::new(leader, 7)
}

fn alive(_: Duration) -> Option<Reply> {
    Some(Ok(RpcResponse::Alive { started: 1 }))
}

fn never(_: Duration) -> Option<Reply> {
    None
}

fn installed_at_25(since: Duration) -> Option<Reply> {
    let vote = Vote::new_committed(1, 1);
    let installed = RpcResponse::Snapshot(SnapshotResponse { vote });
    (since >= Duration::from_secs(25)).then_some(Ok(installed))
}

/// The request ends unanswered, as the node's HTTP client ends one after 30 s.
fn cut_at_30(since: Duration) -> Option<Reply> {
    (since >= Duration::from_secs(30)).then(|| Err("timed out".to_owned()))
}

/// Send `Follower` a snapshot of one piece: how it ends, and when.
async fn send(
    piece: fn(Duration) -> Option<Reply>,
    there: fn(Duration) -> Option<Reply>,
    installed: fn(Duration) -> Option<Reply>,
) -> (Result<Vote, StreamingError<TypeConfig>>, Duration) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[3; 32]).unwrap();
    let path = receiving_file(&db, 1);
    std::fs::write(&path, b"rows").unwrap();
    let snapshot = Snapshot {
        meta: SnapshotMeta {
            last_log_id: Some(covered()),
            ..SnapshotMeta::default()
        },
        snapshot: SnapshotData::File(SnapshotFile {
            id: "sent".to_owned(),
            path,
        }),
    };
    let follower = Arc::new(Follower {
        piece,
        there,
        installed,
        began: Mutex::default(),
        pieces: Mutex::default(),
    });
    let mut to = Connection::to(Arc::clone(&follower) as Arc<dyn Transport>);
    let open = std::future::pending::<ReplicationClosed>();
    let started = Instant::now();
    let ended = to
        .full_snapshot(
            Vote::new_committed(1, 1),
            snapshot,
            open,
            RPCOption::new(TTL),
        )
        .await;
    assert_eq!(*follower.pieces.lock().unwrap(), 1);
    (ended.map(|r| r.vote), started.elapsed())
}

#[tokio::test(start_paused = true)]
async fn a_follower_that_answers_is_waited_for_past_the_limit_of_one_piece() {
    let vote = Vote::new_committed(1, 1);
    let (sent, took) = send(installed_at_25, alive, never).await;
    assert_eq!(sent.unwrap(), vote);
    assert!((25..=26).contains(&took.as_secs()), "{took:?}");
}

/// The install outlasts the request itself: the leader asks whether it has ended.
#[tokio::test(start_paused = true)]
async fn an_install_that_outlasts_its_request_is_asked_about() {
    let (sent, took) = send(cut_at_30, alive, |since| {
        (since >= Duration::from_secs(90)).then_some(Ok(RpcResponse::Append(Ok(None))))
    })
    .await;
    assert_eq!(sent.unwrap(), Vote::new_committed(1, 1));
    assert!((90..=91).contains(&took.as_secs()), "{took:?}");
}

/// A follower that restarted has no snapshot: it is sent again, without waiting.
#[tokio::test(start_paused = true)]
async fn a_follower_that_lost_the_snapshot_is_sent_it_again() {
    let (sent, took) = send(cut_at_30, alive, |_| {
        Some(Ok(RpcResponse::Append(Err(StreamAppendError::Conflict(
            covered(),
        )))))
    })
    .await;
    assert!(
        matches!(sent, Err(StreamingError::Unreachable(_))),
        "{sent:?}"
    );
    assert!((30..=31).contains(&took.as_secs()), "{took:?}");
}

#[tokio::test(start_paused = true)]
async fn a_dead_follower_is_noticed_as_soon_as_before() {
    let (sent, took) = send(never, never, never).await;
    assert!(matches!(sent, Err(StreamingError::Timeout(_))), "{sent:?}");
    assert!((10..=11).contains(&took.as_secs()), "{took:?}");
    // One that dies in the middle of the install.
    let (sent, took) = send(
        never,
        |since| {
            if since.as_secs() < 40 {
                alive(since)
            } else {
                None
            }
        },
        never,
    )
    .await;
    assert!(matches!(sent, Err(StreamingError::Timeout(_))), "{sent:?}");
    assert!((49..=52).contains(&took.as_secs()), "{took:?}");
}

/// One question that fails is no death: only `TTL` without any answer is.
#[tokio::test(start_paused = true)]
async fn a_lost_question_does_not_end_the_wait() {
    let (sent, _) = send(
        installed_at_25,
        |since| match since.as_secs() {
            5..=11 => Some(Err("lost".to_owned())),
            _ => alive(since),
        },
        never,
    )
    .await;
    let _vote = sent.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_follower_that_never_ends_its_install_is_given_up_on() {
    let (sent, took) = send(never, alive, never).await;
    assert!(matches!(sent, Err(StreamingError::Timeout(_))), "{sent:?}");
    assert!((600..=601).contains(&took.as_secs()), "{took:?}");
}

/// A later leader's vote ends the wait: openraft hears of it.
#[tokio::test(start_paused = true)]
async fn a_follower_with_a_greater_vote_names_it() {
    let (sent, _) = send(cut_at_30, alive, |_| {
        Some(Ok(RpcResponse::Append(Err(StreamAppendError::HigherVote(
            Vote::new(2, 3),
        )))))
    })
    .await;
    assert_eq!(sent.unwrap(), Vote::new(2, 3));
}

/// The group's Raft core stopped there: no answer about the install will come.
#[tokio::test(start_paused = true)]
async fn a_follower_that_refuses_the_question_ends_the_wait() {
    let (sent, took) = send(cut_at_30, alive, |_| {
        Some(Ok(RpcResponse::Error("the core stopped".to_owned())))
    })
    .await;
    assert!(matches!(sent, Err(StreamingError::Network(_))), "{sent:?}");
    assert!((30..=31).contains(&took.as_secs()), "{took:?}");
}
