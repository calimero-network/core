//! Refreshes on the production `api::REFRESH_ROTATE_AFTER`: a refresh token
//! younger than it mints a session from the system state at a read index and
//! writes nothing to the system log; an older one is exchanged in the log as
//! every refresh was before. What the log decides still holds at once on
//! every node: a sign-out, a sign-out everywhere, a passkey removal and a
//! recovery end the refresh token whatever node it is presented to, and a
//! token presented again after it was exchanged revokes its session.
//! (`tests/it/cluster.rs` runs the harness's zero: every refresh exchanges.)

use std::collections::BTreeSet;
use std::time::Duration;

use calimero_client::{Client, Passkey, Request, Session};
use calimero_identity::testing::SoftAuthenticator;
use calimero_log::digest::DIGEST_EVERY;
use calimero_log::Comparison;
use calimero_node::api::REFRESH_ROTATE_AFTER;
use calimero_node::error::ApiError;
use calimero_node::node::{SYSTEM_GROUP, SYSTEM_WRITE_TIMEOUT};
use calimero_node::system::shard::session_group;
use calimero_node::system::SystemCmd;
use calimero_node::testing;
use calimero_node::types::RECOVERY_DELAY_SECS;
use reqwest::Method;
use serde_json::json;

use crate::harness;
use crate::harness::poll::{until, EVENTUALLY};
use crate::restore::refresh_caught_up;

use harness::{signed_up, wire, Cluster, ORIGIN};

/// The hash the log keeps a refresh token under.
fn refresh_hash(token: &str) -> String {
    calimero_identity::b64url(&calimero_identity::sha256(token.as_bytes()))
}

/// Whether every node comes to hold `token` as live and never exchanged: no
/// `UseRefresh` applied for it anywhere. A replica applies a write the leader
/// committed a beat later, so each node is waited for.
async fn held_unexchanged(c: &Cluster, token: &str) -> bool {
    let hash = refresh_hash(token);
    let held = || {
        c.nodes.iter().flatten().all(|r| {
            r.node.refresh_sys(token, |s| {
                s.sessions.refresh.contains_key(&hash)
                    && !s.sessions.rotated_refresh.contains_key(&hash)
            })
        })
    };
    for _ in 0..200 {
        if held() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// A client on node `i` holding `session`.
async fn holding(c: &Cluster, i: usize, session: Session) -> Client {
    let client = c.client(i);
    client.use_session(session).await;
    client
}

/// Whether `client`'s refresh is refused `401` (its token no longer opens a
/// session).
async fn refused(client: &Client) -> bool {
    match client.refresh().await {
        Ok(_) => false,
        Err(e) => e.to_string().starts_with("401"),
    }
}

/// A young refresh token refreshes on every node, keeps its value and is never
/// exchanged in the log, and the sessions it mints verify everywhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_young_refresh_token_refreshes_on_every_node_without_a_system_write() {
    let c = Cluster::start_with(3, |cfg| cfg.refresh_rotate_after = REFRESH_ROTATE_AFTER).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let first = alice.session().await.unwrap();
    for round in 0..6 {
        let on = holding(&c, round % 3, alice.session().await.unwrap()).await;
        let s = on.refresh().await.unwrap();
        assert_eq!(s.refresh_token, first.refresh_token, "round {round}");
        for i in 0..3 {
            let other = holding(&c, i, s.clone()).await;
            assert_eq!(
                other.auth().me().await.map(wire).unwrap()["accountId"],
                json!(s.account_id)
            );
        }
    }
    assert!(held_unexchanged(&c, &first.refresh_token).await);
}

/// A sign-out, a sign-out everywhere and a passkey removal, each made through
/// one node, end a kept refresh token on every node at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn revocations_end_a_kept_refresh_token_on_every_node() {
    let c = Cluster::start_with(3, |cfg| cfg.refresh_rotate_after = REFRESH_ROTATE_AFTER).await;
    let (laptop, mut pk) = signed_up(&c, 0, "alice").await;

    // Sign-out: this session's token ends; another of the account's stays.
    let other = c.client(1);
    let _s = other.sign_in(&mut pk).await.unwrap();
    let kept = laptop.refresh().await.unwrap();
    assert!(held_unexchanged(&c, &kept.refresh_token).await);
    let _ok = laptop.auth().logout().await.unwrap();
    for i in 0..3 {
        let holder = holding(&c, i, kept.clone()).await;
        assert!(refused(&holder).await, "signed out, node {i}");
    }
    let still = other.refresh().await.unwrap();
    assert!(other.auth().me().await.is_ok());

    // Sign-out everywhere, made on node 3: every session of the account ends.
    let third = c.client(2);
    let _s = third.sign_in(&mut pk).await.unwrap();
    let thirds = third.refresh().await.unwrap();
    let _ok = third.auth().logout_all().await.unwrap();
    for i in 0..3 {
        for session in [&still, &thirds] {
            let holder = holding(&c, i, session.clone()).await;
            assert!(refused(&holder).await, "signed out everywhere, node {i}");
            let e = holder.auth().me().await.unwrap_err();
            assert!(e.to_string().starts_with("401"), "node {i}: {e}");
        }
    }

    // A passkey removed through one device ends the sessions it opened.
    let device = c.client(0);
    let _s = device.sign_in(&mut pk).await.unwrap();
    let mut phone_key = SoftAuthenticator::new("localhost", ORIGIN);
    let phone_cred = device.add_passkey(&mut phone_key, &mut pk).await.unwrap();
    let phone = c.client(1);
    let _s = phone.sign_in(&mut phone_key).await.unwrap();
    let phones = phone.refresh().await.unwrap();
    assert!(held_unexchanged(&c, &phones.refresh_token).await);
    let _ok = device
        .auth()
        .passkey_remove(&phone_cred, Some(&mut pk))
        .await
        .unwrap();
    for i in 0..3 {
        let holder = holding(&c, i, phones.clone()).await;
        assert!(refused(&holder).await, "passkey removed, node {i}");
    }
    let _s = device.refresh().await.unwrap();
    assert!(
        device.auth().me().await.is_ok(),
        "the other passkey's session stays"
    );
}

/// An account recovery ends the lost device's kept refresh token on every node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_recovery_ends_a_kept_refresh_token() {
    let c = Cluster::start_with(3, |cfg| cfg.refresh_rotate_after = REFRESH_ROTATE_AFTER).await;
    let (alice, mut lost) = signed_up(&c, 0, "alice").await;
    let account = alice.auth().me().await.map(wire).unwrap()["accountId"].clone();
    let code = alice
        .auth()
        .recovery_create(Some(&mut lost))
        .await
        .map(wire)
        .unwrap()["code"]
        .as_str()
        .unwrap()
        .to_owned();
    let kept = alice.refresh().await.unwrap();
    assert!(held_unexchanged(&c, &kept.refresh_token).await);

    let rescuer = c.client(1);
    let mut laptop = SoftAuthenticator::new("localhost", ORIGIN);
    let begin = rescuer
        .auth()
        .account_recovery_begin(&code)
        .await
        .map(wire)
        .unwrap();
    let registration = laptop.create(&begin["options"]);
    let _started = rescuer
        .auth()
        .account_recovery_start(begin["challengeId"].as_str().unwrap(), &code, registration)
        .await
        .unwrap();
    let ms = i64::try_from(RECOVERY_DELAY_SECS * 1000).unwrap();
    for r in c.nodes.iter().flatten() {
        r.node.advance_clock(ms);
    }
    let _finished = c
        .client(2)
        .auth()
        .account_recovery_finish(Some(account.as_str().unwrap()), Some(&mut laptop))
        .await
        .map(wire)
        .unwrap();
    for i in 0..3 {
        let holder = holding(&c, i, kept.clone()).await;
        assert!(refused(&holder).await, "recovered, node {i}");
    }
}

/// A token past the rotation age is exchanged in the log; the old one,
/// presented again on another node, is a stolen copy and ends the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_old_refresh_token_is_exchanged_and_its_reuse_revokes_the_session() {
    let rotate = Duration::from_secs(2);
    let c = Cluster::start_with(3, |cfg| cfg.refresh_rotate_after = rotate).await;
    let (owner, _pk) = signed_up(&c, 0, "owner").await;
    let young = owner.refresh().await.unwrap();
    let first = young.refresh_token.clone();
    assert!(held_unexchanged(&c, &first).await);

    tokio::time::sleep(rotate + Duration::from_millis(1100)).await;
    let rotated = owner.refresh().await.unwrap();
    assert_ne!(rotated.refresh_token, first, "exchanged once old enough");
    let thief = holding(&c, 1, young).await;
    let e = thief.refresh().await.unwrap_err().to_string();
    assert!(e.contains("already used"), "{e}");
    let e = owner.auth().me().await.unwrap_err().to_string();
    assert!(e.starts_with("401"), "{e}");
    assert!(refused(&owner).await, "the new token went with the session");
}

/// An exchange the log took, whose answer never reached the node that asked, is not a second use
/// of the token: its session goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_exchange_whose_answer_is_lost_keeps_its_session() {
    exchanged_with_lost_answers(1, false).await;
}

/// ... also where the node that asked is behind, so only the log can tell it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_exchange_whose_answer_a_node_that_is_behind_lost_keeps_its_session() {
    exchanged_with_lost_answers(1, true).await;
}

/// ... also where every answer is lost, until the node that asked stops trying.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_exchange_that_ran_out_of_time_after_it_was_taken_keeps_its_session() {
    exchanged_with_lost_answers(u32::MAX, false).await;
}

/// ... and where that node is behind too: it asks the log once more.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_exchange_that_ran_out_of_time_on_a_node_that_is_behind_keeps_its_session() {
    exchanged_with_lost_answers(u32::MAX, true).await;
}

/// ... and where it was taken by the last try, once that node caught up.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_exchange_whose_last_answer_is_lost_too_keeps_its_session() {
    use calimero_node::system::shard::{refresh_shard, session_group};

    let (c, leader, asking, session) = signed_in_beside_the_leader().await;
    let group = session_group(refresh_shard(&session.refresh_token).unwrap());
    testing::hold_raft(&c.urls[asking], group, true);
    testing::limit_refresh_writes(&c.urls[asking], Duration::from_secs(3));
    testing::lose_exchange_answers(&c.urls[leader], u32::MAX);
    let owner = holding(&c, asking, session).await;
    let catches_up = async {
        let twice = SYSTEM_WRITE_TIMEOUT + EVENTUALLY;
        until(twice, "it sends the exchange again", || {
            testing::exchanges_sent(&c.urls[asking]) == 2
        })
        .await;
        // Past what that node judges itself: caught up before, it would answer from there.
        let to_lose = testing::exchange_answers_to_lose(&c.urls[leader]);
        until(EVENTUALLY, "the leader loses its answer too", || {
            testing::exchange_answers_to_lose(&c.urls[leader]) < to_lose
        })
        .await;
        testing::hold_raft(&c.urls[asking], group, false);
    };
    let (refreshed, ()) = tokio::join!(owner.refresh(), catches_up);
    let _next = refreshed.unwrap();
    testing::lose_exchange_answers(&c.urls[leader], 0);
    let _again = refresh_caught_up(&owner).await.unwrap();
}

/// A node that is behind answers an exchange its leader took without waiting to apply it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_exchange_is_answered_at_once_on_a_node_that_is_behind() {
    use calimero_node::system::shard::{refresh_shard, session_group};

    // Longer than the refresh may take: one that waited for its node would be too late.
    let read_wait = SYSTEM_WRITE_TIMEOUT / 2 + Duration::from_secs(1);
    let (c, _leader, asking, session) = signed_in_beside_the_leader_waiting(read_wait).await;
    let group = session_group(refresh_shard(&session.refresh_token).unwrap());
    testing::hold_raft(&c.urls[asking], group, true);
    let owner = holding(&c, asking, session).await;
    let asked = tokio::time::Instant::now();
    let _next = owner.refresh().await.unwrap();
    let took = asked.elapsed();
    assert!(took < SYSTEM_WRITE_TIMEOUT / 2, "{took:?}");
    // The new token's session is judged at its group's index, which this node cannot reach yet.
    let failures = || calimero_node::metrics::catch_up_failures_of("session");
    let before = failures();
    assert_eq!(
        owner.auth().me().await.unwrap_err().code(),
        Some("UNAVAILABLE")
    );
    assert!(failures() > before, "the wait that failed is counted");
    testing::hold_raft(&c.urls[asking], group, false);
    let _again = refresh_caught_up(&owner).await.unwrap();
    let _me = owner.auth().me().await.unwrap();
}

/// The exchanges and the reuses, for [`testing::refuse_writes`]: undecided, or refused by the
/// leader before its log judged them.
const EXCHANGES: testing::WriteFilter =
    |cmd| matches!(cmd, SystemCmd::UseRefresh { .. }).then(undecided);
const EXCHANGES_FORBIDDEN: testing::WriteFilter =
    |cmd| matches!(cmd, SystemCmd::UseRefresh { .. }).then(forbidden);
const REUSES: testing::WriteFilter =
    |cmd| matches!(cmd, SystemCmd::RefreshReused { .. }).then(undecided);
const REUSES_FORBIDDEN: testing::WriteFilter =
    |cmd| matches!(cmd, SystemCmd::RefreshReused { .. }).then(forbidden);

const REVOCATIONS_FORBIDDEN: testing::WriteFilter =
    |cmd| matches!(cmd, SystemCmd::RevokeSession { .. }).then(forbidden);

fn undecided() -> ApiError {
    ApiError::unavailable("a test refuses this write")
}

fn forbidden() -> ApiError {
    ApiError::forbidden("a test does not know the node that asks")
}

/// Three nodes and a session every one of them holds: the node that leads its group, one that
/// does not, and the session.
async fn signed_in_beside_the_leader() -> (Cluster, usize, usize, Session) {
    signed_in_beside_the_leader_waiting(Duration::from_secs(2)).await
}

/// ... whose nodes wait `read_wait` for what they read.
async fn signed_in_beside_the_leader_waiting(
    read_wait: Duration,
) -> (Cluster, usize, usize, Session) {
    let c = Cluster::start_with(3, |cfg| cfg.read_wait = read_wait).await;
    let (_owner, mut pk) = signed_up(&c, 0, "owner").await;
    let session = c.client(0).sign_in(&mut pk).await.unwrap();
    assert!(held_unexchanged(&c, &session.refresh_token).await);
    let k = calimero_node::system::shard::refresh_shard(&session.refresh_token).unwrap();
    let leader = session_leader(&c, k).await;
    (c, leader, (leader + 1) % 3, session)
}

/// The node of `c` that leads session group `k`.
async fn session_leader(c: &Cluster, k: u32) -> usize {
    c.session_groups_led().await;
    let mut each = c.nodes.iter().flatten().map(|r| r.node.session_status(k));
    each.position(|s| s.is_some_and(|s| s.is_leader)).unwrap()
}

/// Refreshes on a node that forwards the exchange to a leader which loses `answers` answers,
/// itself `behind` on the session's group or not.
async fn exchanged_with_lost_answers(answers: u32, behind: bool) {
    let (c, leader, asking, session) = signed_in_beside_the_leader().await;
    let token = session.refresh_token.clone();
    let k = calimero_node::system::shard::refresh_shard(&token).unwrap();
    let group = calimero_node::system::shard::session_group(k);
    testing::hold_raft(&c.urls[asking], group, behind);
    testing::lose_exchange_answers(&c.urls[leader], answers);

    let owner = holding(&c, asking, session).await;
    let found_again = async {
        if answers == u32::MAX && behind {
            let twice = SYSTEM_WRITE_TIMEOUT + EVENTUALLY;
            until(twice, "it sends the exchange again", || {
                testing::exchanges_sent(&c.urls[asking]) == 2
            })
            .await;
            assert!(testing::exchange_answers_to_lose(&c.urls[leader]) < answers);
            testing::lose_exchange_answers(&c.urls[leader], 0);
        }
    };
    let (refreshed, ()) = tokio::join!(owner.refresh(), found_again);
    assert_ne!(refreshed.unwrap().refresh_token, token);
    let to_lose = testing::exchange_answers_to_lose(&c.urls[leader]);
    assert!(to_lose < answers, "no answer was lost");
    testing::lose_exchange_answers(&c.urls[leader], 0);
    testing::hold_raft(&c.urls[asking], group, false);
    let _again = refresh_caught_up(&owner).await.unwrap();
    let _me = owner.auth().me().await.unwrap();
    let copy = refresh_raw(&c, asking, json!({ "refreshToken": token })).await;
    assert!(copy.unwrap_err().contains("already used"));
    assert!(refused(&owner).await, "a real second use still ends it");
}

/// A refresh while its session's group elects no leader is answered `503`, and the same token
/// opens a session once it has one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refresh_while_the_session_group_has_no_leader_is_to_be_tried_again() {
    use calimero_node::system::shard::{refresh_shard, session_group};

    let (mut c, leader, asking, session) = signed_in_beside_the_leader().await;
    let k = refresh_shard(&session.refresh_token).unwrap();
    // Without its leader and with the others' votes held, the group elects none.
    for url in &c.urls {
        testing::hold_raft(url, session_group(k), true);
    }
    c.stop(leader).await;
    let node = &c.nodes[asking].as_ref().unwrap().node;
    until(EVENTUALLY, "it sees no leader", || {
        node.session_status(k).is_some_and(|s| s.leader.is_none())
    })
    .await;
    let owner = holding(&c, asking, session).await;
    testing::limit_refreshes(&c.urls[asking], Some(Duration::from_secs(6)));
    let e = owner.refresh().await.unwrap_err().to_string();
    assert!(e.starts_with("503"), "{e}");
    testing::limit_refreshes(&c.urls[asking], None);
    for url in &c.urls {
        testing::hold_raft(url, session_group(k), false);
    }
    let _opened = refresh_caught_up(&owner).await.unwrap();
}

/// An exchange the log never decided is answered `503` by a node that knows the token to be live,
/// and the token opens a session afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_exchange_the_log_did_not_decide_leaves_its_token_live() {
    let (c, leader, asking, session) = signed_in_beside_the_leader().await;
    let owner = holding(&c, asking, session).await;
    for refused in [EXCHANGES, EXCHANGES_FORBIDDEN] {
        testing::refuse_writes(&c.urls[leader], Some(refused));
        let e = owner.refresh().await.unwrap_err().to_string();
        assert!(e.starts_with("503"), "{e}");
        assert!(!testing::refused_writes(&c.urls[leader]).is_empty());
        testing::refuse_writes(&c.urls[leader], None);
        let _opened = refresh_caught_up(&owner).await.unwrap();
    }
}

/// A refresh with too little time left for a write begins none.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refresh_without_the_time_for_a_write_leaves_its_token_live() {
    let (c, _leader, asking, session) = signed_in_beside_the_leader().await;
    let token = session.refresh_token.clone();
    let owner = holding(&c, asking, session).await;
    testing::limit_refreshes(&c.urls[asking], Some(Duration::from_secs(1)));
    let e = owner.refresh().await.unwrap_err().to_string();
    assert!(e.starts_with("503") && e.contains("too little time"), "{e}");
    assert!(held_unexchanged(&c, &token).await);
    testing::limit_refreshes(&c.urls[asking], None);
    let _opened = refresh_caught_up(&owner).await.unwrap();
}

/// Three nodes, one of which holds a session but is behind on root, where its passkey was added
/// a moment ago; no read ends its wait for root by itself.
async fn signed_in_where_root_is_behind() -> (Cluster, usize, Session) {
    let c = Cluster::start_with(3, |cfg| cfg.read_wait = Duration::from_secs(60)).await;
    let (_owner, mut pk) = signed_up(&c, 0, "owner").await;
    c.session_groups_led().await;
    let mut nodes = c.nodes.iter().flatten();
    let leader = nodes
        .position(|r| r.node.system.status().is_leader)
        .unwrap();
    let asking = (leader + 1) % 3;
    let device = c.client(leader);
    let _s = device.sign_in(&mut pk).await.unwrap();
    let before = c.nodes[leader]
        .as_ref()
        .unwrap()
        .node
        .system
        .status()
        .applied;
    let behind = &c.nodes[asking].as_ref().unwrap().node;
    until(EVENTUALLY, "it knows the account", || {
        behind.system.status().applied >= before
    })
    .await;
    testing::hold_raft(&c.urls[asking], SYSTEM_GROUP, true);
    let mut added = SoftAuthenticator::new("localhost", ORIGIN);
    let _id = device.add_passkey(&mut added, &mut pk).await.unwrap();
    let session = device.sign_in(&mut added).await.unwrap();
    assert!(held_unexchanged(&c, &session.refresh_token).await);
    testing::limit_refreshes(&c.urls[asking], Some(Duration::from_secs(4)));
    (c, asking, session)
}

/// A node that is behind on root does not call a passkey removed that it does not know yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_passkey_a_node_does_not_know_yet_is_not_taken_for_removed() {
    let (c, asking, session) = signed_in_where_root_is_behind().await;
    let owner = holding(&c, asking, session).await;
    let asked = tokio::time::Instant::now();
    let e = owner.refresh().await.unwrap_err().to_string();
    assert!(
        e.starts_with("503") && e.contains("behind the cluster"),
        "{e}"
    );
    let took = asked.elapsed();
    assert!(took < Duration::from_secs(10), "{took:?}");
    testing::hold_raft(&c.urls[asking], SYSTEM_GROUP, false);
    testing::limit_refreshes(&c.urls[asking], None);
    let _opened = refresh_caught_up(&owner).await.unwrap();
}

/// ... nor a token unknown that root may hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_token_root_may_hold_is_not_called_unknown_by_a_node_that_is_behind() {
    use calimero_node::system::shard::{refresh_prefix, refresh_shard};

    let (c, asking, session) = signed_in_where_root_is_behind().await;
    let k = refresh_shard(&session.refresh_token).unwrap();
    let body = json!({ "refreshToken": format!("{}{}", refresh_prefix(k), "A".repeat(43)) });
    let asked = tokio::time::Instant::now();
    let e = refresh_raw(&c, asking, body.clone()).await.unwrap_err();
    assert!(
        e.starts_with("503") && e.contains("behind the cluster"),
        "{e}"
    );
    let took = asked.elapsed();
    assert!(took < Duration::from_secs(10), "{took:?}");
    testing::hold_raft(&c.urls[asking], SYSTEM_GROUP, false);
    testing::limit_refreshes(&c.urls[asking], None);
    let e = refresh_raw(&c, asking, body).await.unwrap_err();
    assert!(e.contains("unknown refresh token"), "{e}");
}

/// A write judged on a node that is behind on its group ends by its deadline, however long that
/// node waits for a read.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_write_judged_on_a_node_that_is_behind_ends_by_its_deadline() {
    use calimero_node::system::shard::{refresh_shard, session_group};

    let (c, leader, asking, session) =
        signed_in_beside_the_leader_waiting(Duration::from_secs(60)).await;
    let k = refresh_shard(&session.refresh_token).unwrap();
    testing::hold_raft(&c.urls[asking], session_group(k), true);
    let node = &c.nodes[asking].as_ref().unwrap().node;
    let record = node.refresh_record(&refresh_hash(&session.refresh_token));
    let _exchanged = holding(&c, leader, session).await.refresh().await.unwrap();
    // Refused on this node's own state, so judged again once it caught up.
    let unknown = SystemCmd::UseRefresh {
        old_hash: refresh_hash("a token no node issued"),
        new_hash: refresh_hash("nor this one"),
        record: record.unwrap(),
        now: calimero_node::types::now_secs(),
        signature: String::new(),
    };
    let asked = tokio::time::Instant::now();
    let e = node.sys_write(&unknown).await.unwrap_err();
    assert_eq!(e.status, 503, "{e}");
    let took = asked.elapsed();
    assert!(took < SYSTEM_WRITE_TIMEOUT * 2, "{took:?}");
}

/// A refresh whose writes the log does not take ends within its own limit, not one limit for each.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refresh_ends_within_one_limit() {
    let (c, leader, asking, session) = signed_in_beside_the_leader().await;
    let owner = holding(&c, asking, session).await;
    let limit = Duration::from_secs(4);
    testing::limit_refreshes(&c.urls[asking], Some(limit));
    testing::refuse_writes(&c.urls[leader], Some(EXCHANGES));
    let asked = tokio::time::Instant::now();
    let e = owner.refresh().await.unwrap_err().to_string();
    assert!(e.starts_with("503"), "{e}");
    let took = asked.elapsed();
    assert!(took < Duration::from_secs(10), "{took:?}");
    let given = testing::refused_writes(&c.urls[leader]);
    assert!(
        !given.is_empty() && given.iter().all(|g| *g <= limit),
        "the leader waits no longer than the node that asks: {given:?}"
    );
    assert_eq!(testing::exchanges_sent(&c.urls[asking]), 1);
    assert!(
        e.contains("did not commit this write in") && !e.contains("in 10 s"),
        "the time it was waited for: {e}"
    );
    testing::refuse_writes(&c.urls[leader], None);
    testing::limit_refreshes(&c.urls[asking], None);
    let _opened = refresh_caught_up(&owner).await.unwrap();
}

/// The leader is given the time that is left once its channel is open.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_waits_no_longer_for_a_write_whose_channel_opened_late() {
    let (c, leader, asking, session) = signed_in_beside_the_leader().await;
    let owner = holding(&c, asking, session).await;
    let (limit, opens_in) = (Duration::from_secs(8), Duration::from_secs(3));
    testing::limit_refreshes(&c.urls[asking], Some(limit));
    testing::refuse_writes(&c.urls[leader], Some(EXCHANGES));
    testing::slow_channels(&c.urls[asking], opens_in);
    let e = owner.refresh().await.unwrap_err().to_string();
    assert!(e.starts_with("503"), "{e}");
    let given = testing::refused_writes(&c.urls[leader]);
    assert!(
        !given.is_empty() && given.iter().all(|g| *g <= limit - opens_in),
        "{given:?}"
    );
}

/// A leader that also leads root, whose session group is not open yet, leaves an exchange
/// undecided: root's log is not asked in its place.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_exchange_for_a_group_its_leader_has_not_opened_is_to_be_tried_again() {
    let c = Cluster::start(3).await;
    let (_owner, mut pk) = signed_up(&c, 0, "owner").await;
    c.session_groups_led().await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let leads_root = |i: &usize| node(*i).system.status().is_leader;
    let root = (0..3).find(leads_root).unwrap();
    let mut session = None;
    for _ in 0..100 {
        let s = c.client(0).sign_in(&mut pk).await.unwrap();
        let k = calimero_node::system::shard::refresh_shard(&s.refresh_token).unwrap();
        if node(root).session_status(k).is_some_and(|s| s.is_leader) {
            session = Some(s);
            break;
        }
    }
    let session = session.expect("root's leader leads a session group too");
    assert!(held_unexchanged(&c, &session.refresh_token).await);
    let asking = (root + 1) % 3;
    let owner = holding(&c, asking, session.clone()).await;
    testing::limit_refreshes(&c.urls[asking], Some(Duration::from_secs(6)));
    testing::close_session_groups(&c.urls[root], true);
    let logged = node(root).system.status().last_log;
    let e = owner.refresh().await.unwrap_err().to_string();
    assert!(e.starts_with("503"), "{e}");
    assert!(testing::exchanges_sent(&c.urls[asking]) > 0);
    assert_eq!(node(root).system.status().last_log, logged, "root's log");
    testing::close_session_groups(&c.urls[root], false);
    testing::limit_refreshes(&c.urls[asking], None);
    let _opened = refresh_caught_up(&owner).await.unwrap();
}

/// ... and so does the node that asks, when it leads root itself, by the write's deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_write_for_a_group_this_node_has_not_opened_ends_by_its_deadline() {
    let c = Cluster::start(1).await;
    let (_owner, mut pk) = signed_up(&c, 0, "owner").await;
    let session = c.client(0).sign_in(&mut pk).await.unwrap();
    let node = &c.nodes[0].as_ref().unwrap().node;
    let old_hash = refresh_hash(&session.refresh_token);
    let exchange = SystemCmd::UseRefresh {
        record: node.refresh_record(&old_hash).unwrap(),
        old_hash,
        new_hash: refresh_hash("its successor"),
        now: calimero_node::types::now_secs(),
        signature: String::new(),
    };
    testing::close_session_groups(&c.urls[0], true);
    testing::hold_openings(&c.urls[0], true);
    let written = tokio::time::timeout(SYSTEM_WRITE_TIMEOUT * 2, node.sys_write(&exchange)).await;
    let e = written.expect("ended by its deadline").unwrap_err();
    assert_eq!(e.status, 503, "{e}");
}

/// A node that is behind on a session's group answers an exchange at once also where the group
/// has yet to take the cluster's version.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_exchange_does_not_wait_for_the_groups_marks_on_a_node_that_is_behind() {
    use calimero_node::system::shard::{refresh_shard, session_group};

    let c = Cluster::start_with(3, |cfg| {
        testing::advertise_cluster_version(&cfg.public_url, Some("1.0.0"));
    })
    .await;
    let (_owner, mut pk) = signed_up(&c, 0, "owner").await;
    let session = c.client(0).sign_in(&mut pk).await.unwrap();
    assert!(held_unexchanged(&c, &session.refresh_token).await);
    let k = refresh_shard(&session.refresh_token).unwrap();
    let asking = (session_leader(&c, k).await + 1) % 3;
    testing::hold_raft(&c.urls[asking], session_group(k), true);
    crate::tenant_shards::raise_cluster_version(&c).await;
    let owner = holding(&c, asking, session).await;
    let asked = tokio::time::Instant::now();
    let _next = owner.refresh().await.unwrap();
    let took = asked.elapsed();
    assert!(took < SYSTEM_WRITE_TIMEOUT, "{took:?}");
}

/// Puts token `hash` beside `record`'s in its session: one that expired two days ago.
fn expired_beside(record: &mut calimero_node::types::RefreshRecord, hash: &str) -> SystemCmd {
    record.expires_at = calimero_node::types::now_secs() - 2 * 24 * 60 * 60;
    record.opened_at = record.issued_at();
    SystemCmd::PutSession {
        hash: hash.into(),
        record: record.clone(),
        exchanged: false,
    }
}

/// An expired token the others forgot is no second use of it on a node that still held it: its
/// session goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_expired_token_forgotten_elsewhere_ends_no_session_on_a_node_that_is_behind() {
    use calimero_node::system::shard::{refresh_prefix, refresh_shard};

    let (c, leader, asking, session) = signed_in_beside_the_leader().await;
    crate::tenant_shards::raise_cluster_version(&c).await;
    let k = refresh_shard(&session.refresh_token).unwrap();
    let mut old = session.clone();
    old.refresh_token = format!("{}{}", refresh_prefix(k), "A".repeat(43));
    let hash = refresh_hash(&old.refresh_token);
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let live = refresh_hash(&session.refresh_token);
    let mut record = node(leader).refresh_record(&live).unwrap();
    let put = expired_beside(&mut record, &hash);
    let _put = node(leader).sys_write(&put).await.unwrap();
    let held = |i: usize| node(i).refresh_record(&hash).is_some();
    until(EVENTUALLY, "every node holds it", || (0..3).all(held)).await;

    testing::hold_raft(&c.urls[asking], session_group(k), true);
    let owner = holding(&c, leader, session).await;
    let _next = owner.refresh().await.unwrap();
    until(EVENTUALLY, "the others forgot it", || {
        (0..3).all(|i| held(i) == (i == asking))
    })
    .await;
    let copy = holding(&c, asking, old).await;
    let catches_up = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        testing::hold_raft(&c.urls[asking], session_group(k), false);
    };
    let (refused, ()) = tokio::join!(copy.refresh(), catches_up);
    let e = refused.unwrap_err().to_string();
    let _next = owner.refresh().await.expect("the live token goes on");
    assert!(e.contains("refresh token expired"), "{e}");
}

/// A session group forgets an expired sign-in on every node, once the cluster's version brings it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn every_node_forgets_an_expired_sign_in() {
    let c = Cluster::start_with(3, |cfg| {
        testing::advertise_cluster_version(&cfg.public_url, Some("1.0.17"));
    })
    .await;
    let (_owner, mut pk) = signed_up(&c, 0, "owner").await;
    let owner = c.client(0);
    let session = owner.sign_in(&mut pk).await.unwrap();
    owner.use_session(session.clone()).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let mut record = node
        .refresh_record(&refresh_hash(&session.refresh_token))
        .unwrap();
    let expired = expired_beside(&mut record, "expired");
    let _put = node.sys_write(&expired).await.unwrap();
    let held = || {
        let nodes = c.nodes.iter().flatten();
        nodes.filter(|r| r.node.refresh_record("expired").is_some())
    };

    let _next = owner.refresh().await.unwrap();
    until(EVENTUALLY, "every node holds it", || held().count() == 3).await;
    crate::tenant_shards::raise_cluster_version(&c).await;
    let _next = owner.refresh().await.unwrap();
    until(EVENTUALLY, "every node forgot it", || held().count() == 0).await;
    let _next = owner.refresh().await.expect("the live sign-in goes on");
    agree_past_the_next_digest(&c, &expired).await;
}

/// Writes `put`, one of a session, until its group records a digest: every replica's is the same.
async fn agree_past_the_next_digest(c: &Cluster, put: &SystemCmd) {
    let k = put.session_group().unwrap();
    let nodes: Vec<_> = c.nodes.iter().flatten().map(|r| &r.node).collect();
    let after = nodes[0].session_status(k).unwrap().applied;
    for _ in 0..DIGEST_EVERY {
        let _put = nodes[0].sys_write(put).await.unwrap();
    }
    let mut agree = BTreeSet::new();
    for _ in 0..100 {
        for node in &nodes {
            for found in node.compare_digests().await {
                match found.outcome {
                    _ if found.group != session_group(k) => {}
                    Comparison::Agree { index } if index > after => {
                        let _new = agree.insert(found.peer);
                    }
                    Comparison::Differ { .. } => panic!("{found:?}"),
                    _ => {}
                }
            }
        }
        if agree.len() == nodes.len() - 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("only {agree:?} compared");
}

/// Signing out and ending a session answer `503` when the log did not decide it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_sign_out_the_log_did_not_decide_is_to_be_tried_again() {
    let (c, leader, asking, session) = signed_in_beside_the_leader().await;
    let id = session_id(&session);
    let owner = holding(&c, asking, session).await;
    testing::refuse_writes(&c.urls[leader], Some(REVOCATIONS_FORBIDDEN));
    for ended in [
        owner.auth().session_revoke(&id).await.map(wire),
        owner.auth().logout().await.map(wire),
    ] {
        let e = ended.unwrap_err().to_string();
        assert!(e.starts_with("503"), "{e}");
    }
    assert_eq!(testing::refused_writes(&c.urls[leader]).len(), 2);
    testing::refuse_writes(&c.urls[leader], None);
    let _me = owner.auth().me().await.unwrap();
    let _ended = owner.auth().session_revoke(&id).await.unwrap();
    assert!(refused(&owner).await);
}

/// A node that has not opened a session's group does not take the session for live.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_ended_session_is_not_taken_where_its_group_is_not_open() {
    let c = Cluster::start(1).await;
    let (owner, mut pk) = signed_up(&c, 0, "owner").await;
    let session = c.client(0).sign_in(&mut pk).await.unwrap();
    let ended = holding(&c, 0, session.clone()).await;
    let _me = ended.auth().me().await.unwrap();
    let _ok = (owner.auth().session_revoke(&session_id(&session)).await).unwrap();
    testing::close_session_groups(&c.urls[0], true);
    let e = ended.auth().me().await.unwrap_err().to_string();
    assert!(e.starts_with("503"), "{e}");
    testing::close_session_groups(&c.urls[0], false);
    let e = ended.auth().me().await.unwrap_err().to_string();
    assert!(e.starts_with("401"), "{e}");
}

fn session_id(session: &Session) -> String {
    let claims = calimero_identity::peek_session(&session.session_token).unwrap();
    claims.session
}

/// A node that is behind does not say that a session it may not know yet does not exist.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_a_node_does_not_know_yet_is_not_called_unknown() {
    use calimero_node::system::shard::{session_group, session_shard};

    let (c, _leader, _asking, mine) = signed_in_beside_the_leader().await;
    let (_other, mut pk) = signed_up(&c, 0, "other").await;
    let laptop = c.client(0).sign_in(&mut pk).await.unwrap();
    drop(mine);
    let own = session_shard(&session_id(&laptop));
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let asking = (0..3)
        .find(|i| !node(*i).system.status().is_leader)
        .unwrap();
    let mut held = None;
    for _ in 0..100 {
        let phone = c.client(0).sign_in(&mut pk).await.unwrap();
        let k = session_shard(&session_id(&phone));
        let led = node(asking).session_status(k).is_some_and(|s| s.is_leader);
        if k != own && !led {
            held = Some(k);
            break;
        }
    }
    let k = held.expect("a group this node does not lead");
    testing::hold_raft(&c.urls[asking], session_group(k), true);
    let mut phone = None;
    for _ in 0..200 {
        let s = c.client((asking + 1) % 3).sign_in(&mut pk).await.unwrap();
        if session_shard(&session_id(&s)) == k {
            phone = Some(session_id(&s));
            break;
        }
    }
    let phone = phone.expect("a session of that group");
    let owner = holding(&c, asking, laptop).await;
    let e = owner.auth().session_revoke(&phone).await.unwrap_err();
    assert!(e.to_string().starts_with("503"), "{e}");
    testing::hold_raft(&c.urls[asking], session_group(k), false);
    let ended = ended_caught_up(&owner, &phone).await;
    assert!(ended.is_ok(), "{ended:?}");

    // Nor one that root may hold.
    testing::hold_raft(&c.urls[asking], SYSTEM_GROUP, true);
    let leader = (0..3).find(|i| node(*i).system.status().is_leader).unwrap();
    let _late = signed_up(&c, leader, "late").await;
    let unknown = "A".repeat(22);
    let e = owner.auth().session_revoke(&unknown).await.unwrap_err();
    assert!(e.to_string().starts_with("503"), "{e}");
    testing::hold_raft(&c.urls[asking], SYSTEM_GROUP, false);
    let e = ended_caught_up(&owner, &unknown).await.unwrap_err();
    assert!(e.starts_with("404"), "{e}");
}

/// Ends `session` as `client`, asked again while its node answers `503`.
async fn ended_caught_up(client: &Client, session: &str) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + EVENTUALLY;
    loop {
        match client.auth().session_revoke(session).await {
            Ok(_) => return Ok(()),
            Err(e)
                if e.to_string().starts_with("503") && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// A second use the log could not take is answered `503`, not as if the session had ended; tried
/// again, it ends it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_reuse_the_log_did_not_decide_is_to_be_tried_again() {
    use calimero_node::system::shard::{refresh_shard, session_group};

    let (c, leader, asking, session) = signed_in_beside_the_leader().await;
    let group = session_group(refresh_shard(&session.refresh_token).unwrap());
    testing::hold_raft(&c.urls[asking], group, true);
    let owner = holding(&c, leader, session.clone()).await;
    let _exchanged = owner.refresh().await.unwrap();

    testing::limit_refresh_writes(&c.urls[asking], Duration::from_secs(3));
    let limit = Duration::from_secs(12);
    testing::limit_refreshes(&c.urls[asking], Some(limit));
    let copy = holding(&c, asking, session).await;
    for (tries, refused) in [(1, REUSES_FORBIDDEN), (2, REUSES)] {
        testing::refuse_writes(&c.urls[leader], Some(refused));
        let asked = tokio::time::Instant::now();
        let e = copy.refresh().await.unwrap_err().to_string();
        assert!(e.starts_with("503"), "{e}");
        let took = asked.elapsed();
        assert!(took < limit * 2, "{took:?}");
        assert!(!testing::refused_writes(&c.urls[leader]).is_empty());
        let sent = testing::exchanges_sent(&c.urls[asking]);
        assert_eq!(sent, tries, "an exchange the log refused is not sent again");
    }

    testing::refuse_writes(&c.urls[leader], None);
    testing::limit_refreshes(&c.urls[asking], None);
    let e = copy.refresh().await.unwrap_err().to_string();
    assert!(e.contains("already used"), "{e}");
    assert!(refused(&owner).await, "it ended the session");
}

/// However many refreshes wait for a session group, one task opens it, and it ends with the node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_group_is_opened_once_for_all_and_only_until_the_node_stops() {
    let mut c = Cluster::start(1).await;
    let (_owner, mut pk) = signed_up(&c, 0, "owner").await;
    let session = c.client(0).sign_in(&mut pk).await.unwrap();
    let url = c.urls[0].clone();
    testing::close_session_groups(&url, true);
    testing::hold_openings(&url, true);
    let body = json!({ "refreshToken": session.refresh_token });
    let ask = || refresh_raw(&c, 0, body.clone());
    let (a, b) = tokio::join!(ask(), ask());
    for e in [a.unwrap_err(), b.unwrap_err()] {
        assert!(e.starts_with("503"), "{e}");
    }
    assert_eq!(testing::openings_begun(&url), Some(1));
    let node = std::sync::Arc::downgrade(&c.nodes[0].as_ref().unwrap().node);
    c.stop(0).await;
    until(EVENTUALLY, "the opening let the node go", || {
        node.strong_count() == 0
    })
    .await;
}

/// A refresh goes on once its session group opened, also where the first tries to open it failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refresh_goes_on_once_its_session_group_opened() {
    let c = Cluster::start(1).await;
    let (_owner, mut pk) = signed_up(&c, 0, "owner").await;
    let session = c.client(0).sign_in(&mut pk).await.unwrap();
    let owner = holding(&c, 0, session).await;
    for failures in [0, 2] {
        testing::open_after(&c.urls[0], failures);
        let _opened = owner.refresh().await.unwrap();
        assert_eq!(testing::openings_begun(&c.urls[0]), Some(failures + 1));
    }
}

/// A node that opened no session group answers `503` once its wait for one ends, without asking
/// root's log.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refresh_on_a_node_without_its_session_groups_asks_nothing_of_root() {
    let c = Cluster::start(3).await;
    let (_owner, mut pk) = signed_up(&c, 0, "owner").await;
    let session = c.client(0).sign_in(&mut pk).await.unwrap();
    assert!(held_unexchanged(&c, &session.refresh_token).await);
    let owner = holding(&c, 0, session).await;
    testing::close_session_groups(&c.urls[0], true);
    // A write to root now waits until its deadline.
    let hold = |held| {
        for url in &c.urls {
            testing::hold_raft(url, SYSTEM_GROUP, held);
        }
    };
    hold(true);
    let asked = tokio::time::Instant::now();
    let e = owner.refresh().await.unwrap_err().to_string();
    assert!(e.starts_with("503"), "{e}");
    assert!(
        asked.elapsed() < SYSTEM_WRITE_TIMEOUT,
        "{:?}",
        asked.elapsed()
    );
    hold(false);
    testing::close_session_groups(&c.urls[0], false);
    let _opened = refresh_caught_up(&owner).await.unwrap();
}

/// A device key for the holder tests: a P-256 key as a browser's non-extractable
/// WebCrypto key is, its raw public point as the session names it.
pub(crate) struct Holder {
    pair: ring::signature::EcdsaKeyPair,
    pub(crate) public: String,
}

impl Holder {
    pub(crate) fn new() -> Self {
        use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let public = calimero_identity::b64url(pair.public_key().as_ref());
        Self { pair, public }
    }

    /// Its proof for `token`, made at `at`.
    pub(crate) fn proof(&self, token: &str, at: u64) -> serde_json::Value {
        let message = calimero_node::proof::refresh_holder_message(&refresh_hash(token), at);
        let rng = ring::rand::SystemRandom::new();
        let signature = self.pair.sign(&rng, &message).unwrap();
        json!({ "at": at, "signature": calimero_identity::b64url(signature.as_ref()) })
    }
}

pub(crate) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// `client` signs in with `pk`, binding the session to `holder`'s key.
pub(crate) async fn sign_in_held(
    client: &Client,
    pk: &mut SoftAuthenticator,
    holder: &Holder,
) -> Session {
    let begin = client
        .transport()
        .json(
            Request::new(Method::POST, "auth/passkey/login/begin")
                .json(json!({ "holderKey": holder.public })),
        )
        .await
        .unwrap();
    let challenge =
        calimero_identity::from_b64url(begin["options"]["challenge"].as_str().unwrap()).unwrap();
    let assertion = pk.get(&challenge);
    let id = begin["challengeId"].as_str().unwrap();
    client.auth().login_finish(id, assertion).await.unwrap()
}

/// `POST /auth/refresh` on node `i` with `body`, signed out: the answer, or the refusal's text.
pub(crate) async fn refresh_raw(
    c: &Cluster,
    i: usize,
    body: serde_json::Value,
) -> Result<serde_json::Value, String> {
    c.client(i)
        .transport()
        .json(Request::new(Method::POST, "auth/refresh").json(body))
        .await
        .map_err(|e| e.to_string())
}

/// A session bound to a holder key refreshes only with that key's proof, on any node: the
/// token alone, copied off the device, is refused, as is a proof by another key, a stale
/// one, or one for another token. None of those spends the token or ends the session, and
/// the token lives 7 days rather than 30.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_holder_bound_refresh_token_refreshes_only_with_its_holders_proof() {
    let c = Cluster::start_with(3, |cfg| cfg.refresh_rotate_after = REFRESH_ROTATE_AFTER).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let device = Holder::new();
    let s = sign_in_held(&alice, &mut pk, &device).await;
    let token = s.refresh_token.clone();

    let hash = refresh_hash(&token);
    let record = alice_record(&c, &hash).await;
    assert_eq!(record.holder.as_deref(), Some(device.public.as_str()));
    let lifetime = record.expires_at - now();
    assert!(
        lifetime <= 7 * 24 * 3600 && lifetime > 7 * 24 * 3600 - 120,
        "a holder-bound token lives 7 days: {lifetime}"
    );

    let stolen = json!({ "refreshToken": token });
    for i in 0..3 {
        let e = refresh_raw(&c, i, stolen.clone()).await.unwrap_err();
        assert!(e.starts_with("401 HOLDER_PROOF_REQUIRED"), "{e}");
    }
    let thief = Holder::new();
    let e = refresh_raw(
        &c,
        1,
        json!({ "refreshToken": token, "holderProof": thief.proof(&token, now()) }),
    )
    .await
    .unwrap_err();
    assert!(e.starts_with("401 BAD_HOLDER_PROOF"), "another key: {e}");
    let e = refresh_raw(
        &c,
        1,
        json!({ "refreshToken": token, "holderProof": device.proof(&token, now() - 600) }),
    )
    .await
    .unwrap_err();
    assert!(e.starts_with("401 BAD_HOLDER_PROOF"), "stale: {e}");
    let e = refresh_raw(
        &c,
        1,
        json!({ "refreshToken": token, "holderProof": device.proof("rt_other", now()) }),
    )
    .await
    .unwrap_err();
    assert!(
        e.starts_with("401 BAD_HOLDER_PROOF"),
        "another token's: {e}"
    );

    for i in 0..3 {
        let fresh = refresh_raw(
            &c,
            i,
            json!({ "refreshToken": token, "holderProof": device.proof(&token, now()) }),
        )
        .await
        .unwrap();
        assert_eq!(
            fresh["refreshToken"],
            json!(token),
            "kept while young, node {i}"
        );
        let on = holding(
            &c,
            i,
            Session {
                session_token: fresh["sessionToken"].as_str().unwrap().to_owned(),
                ..s.clone()
            },
        )
        .await;
        assert_eq!(
            on.auth().me().await.map(wire).unwrap()["accountId"],
            json!(s.account_id)
        );
    }
    assert!(
        held_unexchanged(&c, &token).await,
        "no refusal spent the token"
    );
}

/// An exchanged holder-bound token's successor is bound to the same key, and keeps
/// the 7-day lifetime.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_exchanged_holder_bound_token_stays_bound() {
    let rotate = Duration::from_secs(2);
    let c = Cluster::start_with(3, |cfg| cfg.refresh_rotate_after = rotate).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let device = Holder::new();
    let first = sign_in_held(&alice, &mut pk, &device).await.refresh_token;
    tokio::time::sleep(rotate + Duration::from_millis(1100)).await;

    let next = refresh_raw(
        &c,
        2,
        json!({ "refreshToken": first, "holderProof": device.proof(&first, now()) }),
    )
    .await
    .unwrap();
    let next = next["refreshToken"].as_str().unwrap().to_owned();
    assert_ne!(next, first, "exchanged once old enough");
    let record = alice_record(&c, &refresh_hash(&next)).await;
    assert_eq!(record.holder.as_deref(), Some(device.public.as_str()));
    assert!(record.expires_at - now() <= 7 * 24 * 3600);
    let e = refresh_raw(&c, 0, json!({ "refreshToken": next }))
        .await
        .unwrap_err();
    assert!(e.starts_with("401 HOLDER_PROOF_REQUIRED"), "{e}");
}

/// A copy of an exchanged holder-bound token, presented without the device key's proof (or with
/// another key's), signs nobody out: the owner's session keeps refreshing on every node. Only
/// that key's proof for the old token is taken as a reuse, and then the session ends as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_copied_old_holder_bound_token_cannot_sign_its_owner_out() {
    let rotate = Duration::from_secs(2);
    let c = Cluster::start_with(3, |cfg| cfg.refresh_rotate_after = rotate).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let device = Holder::new();
    let old = sign_in_held(&alice, &mut pk, &device).await.refresh_token;
    tokio::time::sleep(rotate + Duration::from_millis(1100)).await;
    let next = refresh_raw(
        &c,
        1,
        json!({ "refreshToken": old, "holderProof": device.proof(&old, now()) }),
    )
    .await
    .unwrap()["refreshToken"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(next, old, "exchanged once old enough");

    let thief = Holder::new();
    for i in 0..3 {
        let e = refresh_raw(&c, i, json!({ "refreshToken": old }))
            .await
            .unwrap_err();
        assert!(e.starts_with("401 HOLDER_PROOF_REQUIRED"), "node {i}: {e}");
        let e = refresh_raw(
            &c,
            i,
            json!({ "refreshToken": old, "holderProof": thief.proof(&old, now()) }),
        )
        .await
        .unwrap_err();
        assert!(e.starts_with("401 BAD_HOLDER_PROOF"), "node {i}: {e}");
    }
    // The owner was not signed out: the current token still refreshes, on every node.
    for i in 0..3 {
        let fresh = refresh_raw(
            &c,
            i,
            json!({ "refreshToken": next, "holderProof": device.proof(&next, now()) }),
        )
        .await;
        assert!(fresh.is_ok(), "node {i}: {fresh:?}");
    }

    // The device's own proof for the old token is a reuse, which still ends the session.
    let e = refresh_raw(
        &c,
        2,
        json!({ "refreshToken": old, "holderProof": device.proof(&old, now()) }),
    )
    .await
    .unwrap_err();
    assert!(e.contains("already used"), "{e}");
    let e = refresh_raw(
        &c,
        0,
        json!({ "refreshToken": next, "holderProof": device.proof(&next, now()) }),
    )
    .await
    .unwrap_err();
    assert!(e.starts_with("401"), "the session went with the reuse: {e}");
}

/// A holder key that is not an uncompressed P-256 point is refused before the ceremony.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_malformed_holder_key_is_refused_at_sign_in() {
    let c = Cluster::start(1).await;
    let e = c
        .client(0)
        .transport()
        .json(
            Request::new(Method::POST, "auth/passkey/login/begin")
                .json(json!({ "holderKey": calimero_identity::b64url(&[2; 33]) })),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(e.starts_with("400 BAD_HOLDER_KEY"), "{e}");
}

/// The refresh record every node holds under `hash`, once one holds it.
async fn alice_record(c: &Cluster, hash: &str) -> calimero_node::types::RefreshRecord {
    for _ in 0..200 {
        if let Some(r) = c.nodes[0]
            .as_ref()
            .and_then(|r| r.node.refresh_record(hash))
        {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no node holds the refresh record");
}

/// With a system read-index lease (`Config::sys_read_lease`), refreshes made
/// back to back by many sessions at once all succeed: the lookup of a token this
/// node has not applied yet catches up by a round of its own, never a leased
/// index from before the exchange that issued it, which would call the new
/// token unknown and end the client's session.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lease_never_hides_the_token_the_last_refresh_issued() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.sys_read_lease = Duration::from_millis(50);
    })
    .await;
    let (_alice, mut pk) = signed_up(&c, 0, "alice").await;
    let mut sessions = Vec::new();
    for s in 0..24 {
        let cl = c.client(s % 3);
        let _s = cl.sign_in(&mut pk).await.unwrap();
        sessions.push(cl);
    }
    let refreshing = sessions.into_iter().enumerate().map(|(s, cl)| async move {
        for i in 0..25 {
            if let Err(e) = cl.refresh().await {
                return Err(format!("session {s}, refresh {i}: {e}"));
            }
        }
        Ok(())
    });
    let failed: Vec<String> = futures_util::future::join_all(refreshing)
        .await
        .into_iter()
        .filter_map(Result::err)
        .collect();
    assert!(
        failed.is_empty(),
        "{} failed, first: {:?}",
        failed.len(),
        failed.first()
    );
}

/// Signing out everywhere answers success only once every session group took the
/// revocation: one that cannot commit it in time answers `503`, never a `200` over
/// sessions that still live, and is tried again in the background, so once it can commit
/// the sessions it holds end.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn sign_out_everywhere_is_not_answered_while_a_session_group_has_not_taken_it() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let held = calimero_node::Node::session_group_ids()[0];
    let dirs: Vec<_> = (0..3)
        .map(|i| c.nodes[i].as_ref().unwrap().node.config.data_dir.clone())
        .collect();
    for d in &dirs {
        calimero_log::testing::hold_apply(d, held);
    }
    let asked = std::time::Instant::now();
    let out = alice.auth().logout_all().await;
    let took = asked.elapsed();
    for d in &dirs {
        calimero_log::testing::release_apply(d, held);
    }
    let err = out.expect_err("a session group that did not revoke must not be answered as done");
    assert_eq!(err.code(), Some("UNAVAILABLE"), "{err}");
    // One write's waits share one deadline: bringing the held group's replica up to root's
    // marks, then proposing to it, used to wait `SYSTEM_WRITE_TIMEOUT` each, so the answer
    // came after about twice it whenever root's marks had moved (a cluster raising its
    // version as it starts), past the test runner's limit on a loaded machine.
    let bound = calimero_node::node::SYSTEM_WRITE_TIMEOUT + std::time::Duration::from_secs(5);
    assert!(took < bound, "answered after {took:?}, past {bound:?}");
}
