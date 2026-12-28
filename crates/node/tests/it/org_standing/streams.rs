//! An open event, presence or watch stream sends only what it judged on the organization's own group,
//! and loses nothing while it waits for that group.

use std::pin::Pin;

use calimero_node::presence::Update;
use calimero_node::system::shard;
use calimero_node::testing::silence_raft;
use futures_util::{Stream, StreamExt};

use super::*;
use crate::common;
use crate::component_cluster::{join_org, new_org};

pub(crate) type Frames = Pin<Box<dyn Stream<Item = (String, String, Value)> + Send>>;

/// Long enough for a frame that is not held up to arrive.
const NOTHING_SENT: Duration = Duration::from_millis(800);

pub(super) async fn next(stream: &mut Frames) -> Option<(String, String, Value)> {
    let within = tokio::time::timeout(Duration::from_secs(20), stream.next());
    within.await.expect("a frame, or the stream's end")
}

/// Nothing arrives, and the stream is still open.
pub(super) async fn silent(stream: &mut Frames) {
    let sent = tokio::time::timeout(NOTHING_SENT, stream.next()).await;
    assert!(
        sent.is_err(),
        "nothing is sent before it is judged: {sent:?}"
    );
}

async fn events(by: &Client, app: &str, from: u64) -> Frames {
    Box::pin(by.events(app, from).await.unwrap())
}

/// The app's presence stream, past its snapshot.
pub(super) async fn presence(by: &Client, app: &str) -> Frames {
    let mut stream: Frames = Box::pin(by.presence_stream(app).await.unwrap());
    assert_eq!(next(&mut stream).await.unwrap().1, "snapshot");
    stream
}

async fn announce(by: &Client, app: &str, text: &str) {
    let _ok = call(by, app, "announce", json!({ "text": text }))
        .await
        .unwrap();
}

pub(super) async fn publish(by: &Client, app: &str, seq: u64) {
    let _ok = by
        .apps()
        .presence_publish(app, seq, Some(Some(&format!("{seq:02x}"))), None)
        .await
        .unwrap();
}

/// A change made on `node` itself, which needs no answer of the organization's group.
pub(super) fn publish_on(node: &Arc<Node>, app: &str, seq: u64) {
    node.publish_presence(Update {
        app: app.to_owned(),
        account: "someone".into(),
        device: "device".into(),
        seq,
        state: Some(format!("{seq:02x}")),
        to: Vec::new(),
        visitor: false,
    });
}

async fn placed(lease_ms: u64) -> Placed {
    Placed::start(lease_ms, "team-space", Reach::Org, "member").await
}

fn patient(cfg: &mut calimero_node::Config) {
    cfg.read_wait = Duration::from_secs(10);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_event_waits_for_the_organizations_group() {
    let mut p = placed(0).await;
    let mut stream = events(&p.bob, &p.app, 0).await;
    announce(&p.alice, &p.app, "before").await;
    assert_eq!(next(&mut stream).await.unwrap().2["text"], "before");

    let held = p.hold_org(p.entry);
    p.remove().await;
    announce(&p.alice, &p.app, "after").await;
    silent(&mut stream).await;
    drop(held);
    let caught_up = Instant::now();
    assert_eq!(next(&mut stream).await, None, "the removal ends the stream");
    let took = caught_up.elapsed();
    assert!(
        took < p.node(p.entry).config.read_wait,
        "asked again: {took:?}"
    );
}

/// An app's event can overtake the system logs on the replica that serves a removed member's stream:
/// it was made after the removal, so it waits until the replica applied them, and is never sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_event_after_a_removal_never_reaches_the_removed_member_on_a_lagging_replica() {
    let mut p = placed(0).await;
    let mut stream = events(&p.bob, &p.app, 0).await;
    announce(&p.alice, &p.app, "one").await;
    assert_eq!(next(&mut stream).await.unwrap().2["text"], "one");

    let entry = Arc::clone(p.node(p.entry));
    let held = (Held::new(&entry, SYSTEM_GROUP), p.hold_org(p.entry));
    p.remove().await;
    let mirrored = entry.sys(|s| s.orgs.records[&p.org].role(&p.bob_id).is_some());
    let own = entry.org_of(&p.org).unwrap().role(&p.bob_id).is_some();
    assert!(mirrored && own, "the replica still holds Bob's membership");
    let before = entry.hosted(&p.app).unwrap().applied();
    announce(&p.alice, &p.app, "two").await;
    until(EVENTUALLY, "the event is on the replica", || {
        entry.hosted(&p.app).unwrap().applied() > before
    })
    .await;
    silent(&mut stream).await;
    drop(held);
    assert_eq!(next(&mut stream).await, None, "the removal ends the stream");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_presence_change_waits_for_the_organizations_group() {
    let mut p = placed(0).await;
    let mut stream = presence(&p.bob, &p.app).await;
    publish(&p.alice, &p.app, 1).await;
    assert_eq!(next(&mut stream).await.unwrap().1, "presence");

    let held = p.hold_org(p.entry);
    p.remove().await;
    publish(&p.alice, &p.app, 2).await;
    silent(&mut stream).await;
    drop(held);
    assert_eq!(next(&mut stream).await, None, "the removal ends the stream");
}

/// Bob's watch stream on an app with a view, and the watch he holds on it.
pub(super) async fn watching(p: &Placed) -> (Frames, String) {
    let stream = p.bob.watch_stream(&p.app, None).await.unwrap();
    let args = json!({ "key": "k" });
    let watch = p.bob.add_watch(&p.app, &stream.id, "get", args, None).await;
    (stream.frames, watch.unwrap().sub)
}

/// While held, `node` judges the watches that are due and runs none of their views.
pub(crate) async fn held_runs(node: &Node) -> tokio::sync::SemaphorePermit<'_> {
    let runs = &node.watches.runs.permits;
    let all = u32::try_from(runs.available_permits()).unwrap();
    runs.acquire_many(all).await.unwrap()
}

pub(crate) async fn set(by: &Client, app: &str, value: &str) {
    let _ok = call(by, app, "set", json!({ "key": "k", "value": value }))
        .await
        .unwrap();
}

async fn ended(stream: &mut Frames, sub: &str) {
    let (_, kind, data) = next(stream).await.expect("the watch's end");
    assert_eq!(kind, "watch-ended", "{data}");
    assert_eq!(data, json!({ "sub": sub, "reason": "access-lost" }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_live_view_waits_for_the_organizations_group() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let (mut stream, sub) = watching(&p).await;
    set(&p.alice, &p.app, "before").await;
    assert_eq!(next(&mut stream).await.unwrap().2["answer"], "before");

    let held = p.hold_org(p.entry);
    p.remove().await;
    set(&p.alice, &p.app, "after").await;
    silent(&mut stream).await;
    drop(held);
    ended(&mut stream, &sub).await;
}

/// A live view that runs some time after its reader was judged is sent once they are judged again,
/// on the organization's group as it is then.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_live_view_is_judged_again_before_it_is_sent() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let (mut stream, sub) = watching(&p).await;
    set(&p.alice, &p.app, "before").await;
    assert_eq!(next(&mut stream).await.unwrap().2["answer"], "before");

    let node = Arc::clone(p.node(p.entry));
    let runs = held_runs(&node).await;
    set(&p.alice, &p.app, "after").await;
    silent(&mut stream).await;
    let held = p.hold_org(p.entry);
    p.remove().await;
    set(&p.alice, &p.app, "later").await;
    drop(runs);
    silent(&mut stream).await;
    drop(held);
    ended(&mut stream, &sub).await;
}

/// What ends Bob's right to a live view that waits to run.
#[derive(Clone, Copy, PartialEq)]
enum Lost {
    SignedOut,
    SignedOutEverywhere,
    Removed,
    Moved,
}

/// A live view's new answer is not sent once its reader's right to it ended through another node,
/// though the node that ran the view has not applied that yet.
async fn a_new_answer_is_not_sent_once(lost: Lost, lease_ms: u64) {
    let mut p = Placed::start(lease_ms, "fixture-kv", Reach::Org, "member").await;
    let session = session_led_elsewhere(&mut p).await;
    let target = org_of(&p.alice).await;
    let (mut stream, sub) = watching(&p).await;
    set(&p.alice, &p.app, "before").await;
    assert_eq!(next(&mut stream).await.unwrap().2["answer"], "before");

    let node = Arc::clone(p.node(p.entry));
    let runs = held_runs(&node).await;
    set(&p.alice, &p.app, "after").await;
    silent(&mut stream).await;
    let elsewhere = p.c.client(p.behind);
    elsewhere.use_session(p.bob.session().await.unwrap()).await;
    let held = [
        Held::new(&node, SYSTEM_GROUP),
        Held::new(&node, session),
        p.hold_org(p.entry),
    ];
    match lost {
        Lost::SignedOut => drop(elsewhere.auth().logout().await.unwrap()),
        Lost::SignedOutEverywhere => drop(elsewhere.auth().logout_all().await.unwrap()),
        Lost::Removed => p.remove().await,
        Lost::Moved => p.move_to(&target).await,
    }
    drop(runs);
    silent(&mut stream).await;
    drop(held);
    ended(&mut stream, &sub).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_new_answer_is_not_sent_once_signed_out() {
    a_new_answer_is_not_sent_once(Lost::SignedOut, LONG_LEASE).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_new_answer_is_not_sent_once_signed_out_everywhere() {
    a_new_answer_is_not_sent_once(Lost::SignedOutEverywhere, LONG_LEASE).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_new_answer_is_not_sent_once_removed() {
    a_new_answer_is_not_sent_once(Lost::Removed, LONG_LEASE).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_new_answer_is_not_sent_once_the_app_moved() {
    a_new_answer_is_not_sent_once(Lost::Moved, LONG_LEASE).await;
}

/// Bob's watch stream with a watch on each of the first `n` keys `fill` writes, and their ids.
async fn watching_filled(p: &Placed, n: usize) -> (Frames, Vec<String>) {
    let stream = p.bob.watch_stream(&p.app, None).await.unwrap();
    let mut subs = Vec::new();
    for i in 0..n {
        let args = json!({ "key": format!("fill-{i}") });
        let watch = p.bob.add_watch(&p.app, &stream.id, "get", args, None).await;
        subs.push(watch.unwrap().sub);
    }
    (stream.frames, subs)
}

async fn fill(by: &Client, app: &str, n: usize) {
    let _ok = call(by, app, "fill", json!({ "n": n, "size": 1 }))
        .await
        .unwrap();
}

/// Views that finish while their reader is judged share the next judgement: 64 answers to one
/// change cost a few rounds.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn live_views_that_finish_meanwhile_are_judged_together() {
    const WATCHES: usize = 64;
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let (mut stream, _subs) = watching_filled(&p, WATCHES).await;

    let node = Arc::clone(p.node(p.entry));
    let runs = held_runs(&node).await;
    fill(&p.alice, &p.app, WATCHES).await;
    silent(&mut stream).await;
    let held = p.hold_org(p.entry);
    p.team_row("readOnly").await;
    let before = node.tenant_rounds(&p.org);
    drop(runs);
    silent(&mut stream).await;
    drop(held);
    for _ in 0..WATCHES {
        assert_eq!(next(&mut stream).await.unwrap().2["answer"], "x");
    }
    let rounds = node.tenant_rounds(&p.org) - before;
    assert!(rounds <= 4, "{rounds} rounds for {WATCHES} answers");
}

/// A view that takes long holds up its own answer only.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_slow_live_view_holds_up_no_other() {
    let p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let (mut stream, subs) = watching_filled(&p, 2).await;

    let node = p.node(p.entry);
    let caller = &node.watches.stream_of(&subs[0]).unwrap().holder.caller;
    let slot = node.watches.runs.slot((
        p.app.clone(),
        "get".to_owned(),
        json!({ "key": "fill-0" }).to_string(),
        Some(serde_json::to_string(caller).unwrap()),
    ));
    let slow = slot.lock().await;
    fill(&p.alice, &p.app, 2).await;
    assert_eq!(next(&mut stream).await.unwrap().2["sub"], subs[1].as_str());
    silent(&mut stream).await;
    drop(slow);
    assert_eq!(next(&mut stream).await.unwrap().2["sub"], subs[0].as_str());
}

/// A session that ends while its stream waits for the organization's group counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_ended_during_the_wait_ends_its_stream() {
    let mut p = placed(0).await;
    let mut stream = presence(&p.bob, &p.app).await;

    let held = p.hold_org(p.entry);
    p.team_row("readOnly").await;
    publish(&p.alice, &p.app, 1).await;
    silent(&mut stream).await;
    p.bob.auth().logout().await.unwrap();
    drop(held);
    assert_eq!(
        next(&mut stream).await,
        None,
        "signed out before it was sent"
    );
}

/// The snapshot takes a round of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_presence_snapshot_is_judged_on_a_round_of_its_own() {
    let mut p = placed(LONG_LEASE).await;
    publish(&p.alice, &p.app, 1).await;
    drop(presence(&p.bob, &p.app).await);

    let held = p.hold_org(p.entry);
    p.remove().await;
    let opened = p.bob.presence_stream(&p.app).await.map(|_| ());
    let e = opened.expect_err("the snapshot waits for its own round");
    assert!(matches!(e, Error::Api { status: 503, .. }), "{e}");
    drop(held);
}

/// An event stream of a node behind for longer than its read wait tries again and sends all of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_event_stream_outlasts_a_node_behind_for_longer_than_a_read_wait() {
    let mut p = placed(0).await;
    let mut stream = events(&p.bob, &p.app, 0).await;
    let held = p.hold_org(p.entry);
    p.team_row("readOnly").await;
    let began = Instant::now();
    for text in ["one", "two"] {
        announce(&p.alice, &p.app, text).await;
    }
    let past = began + p.node(p.entry).config.read_wait * 5 / 4;
    tokio::time::sleep_until(past.into()).await;
    silent(&mut stream).await;
    drop(held);
    for text in ["one", "two"] {
        let (_, _, event) = next(&mut stream).await.expect("the stream stays open");
        assert_eq!(event["text"], text);
    }
}

/// An event stream that cannot judge for as long as it may ends, and the one the member opens
/// from the last entry it saw gets every event the first did not send.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_event_stream_that_cannot_judge_ends_and_the_next_goes_on_from_there() {
    let mut p = placed(0).await;
    let mut stream = events(&p.bob, &p.app, 0).await;
    announce(&p.alice, &p.app, "one").await;
    let (id, _, seen) = next(&mut stream).await.unwrap();
    assert_eq!(seen["text"], "one");

    let limit = Duration::from_millis(500);
    p.node(p.entry).end_event_streams_after(limit);
    let held = p.hold_org(p.entry);
    p.team_row("readOnly").await;
    let began = Instant::now();
    for text in ["two", "three"] {
        announce(&p.alice, &p.app, text).await;
    }
    assert_eq!(next(&mut stream).await, None, "ends, with nothing sent");
    let took = began.elapsed();
    drop(held);
    assert!(took >= limit, "took {took:?}");

    // An entry may hold more events than a stream sent of it: ask from that entry again.
    let last: u64 = id.split(':').next().unwrap().parse().unwrap();
    let mut stream = eventually(EVENTUALLY, "the stream opens again", || async {
        let opened = p.bob.events(&p.app, last).await;
        opened.map(|s| -> Frames { Box::pin(s) })
    })
    .await;
    let (again, ..) = next(&mut stream).await.unwrap();
    assert_eq!(again, id, "seen already");
    for text in ["two", "three"] {
        assert_eq!(next(&mut stream).await.unwrap().2["text"], text);
    }
}

/// An organization of Alice's and Bob's whose group node `entry` does not lead.
async fn another_org(p: &mut Placed) -> String {
    for _ in 0..12 {
        let org = shared_org(&p.alice, &mut p.a, &p.bob).await;
        let _placed = p.c.follower_of(&org).await;
        if !p.node(p.entry).leads_org(&org) {
            return org;
        }
    }
    panic!("node {} led every organization", p.entry);
}

/// Bob signed in with a session whose group node `entry` does not lead.
async fn session_led_elsewhere(p: &mut Placed) -> calimero_log::GroupId {
    for _ in 0..64 {
        let token = p.bob.session().await.unwrap().refresh_token;
        let group = shard::session_group(shard::refresh_shard(&token).unwrap());
        if !p.node(p.entry).session_leads().contains(&(group, true)) {
            return group;
        }
        let _s = p.bob.sign_in(&mut p.b).await.unwrap();
    }
    panic!("node {} leads every session group", p.entry);
}

/// Stop node `entry` applying `group`, which has an entry of Bob's session to apply.
async fn hold_session(p: &Placed, group: calimero_log::GroupId) -> Held {
    let held = Held::new(p.node(p.entry), group);
    let elsewhere = p.c.client(p.behind);
    elsewhere.use_session(p.bob.session().await.unwrap()).await;
    let _s = elsewhere.refresh().await.unwrap();
    held
}

/// Stop node `entry` applying the group of `org`, which then removes Bob.
async fn behind_a_removal(p: &mut Placed, org: &str) -> Held {
    let node = p.node(p.entry);
    let held = Held::new(node, node.sys(|s| s.tenant_groups[org]));
    let _ok = p
        .alice
        .orgs()
        .remove_member(org, &p.bob_id, Some(&mut p.a))
        .await
        .unwrap();
    held
}

/// An app that moves while its stream waits for the session is judged where it is now, within one
/// read wait. The node stops applying that group before the app is in it, or once it `arrived`.
async fn a_moved_app_is_judged_where_it_is(arrived: bool) {
    let mut p = placed(0).await;
    let target = another_org(&mut p).await;
    let group = session_led_elsewhere(&mut p).await;
    let mut stream = presence(&p.bob, &p.app).await;
    let node = Arc::clone(p.node(p.entry));
    let mut held_target = None;
    if !arrived {
        held_target = Some(behind_a_removal(&mut p, &target).await);
    }

    let session = hold_session(&p, group).await;
    let began = Instant::now();
    publish_on(&node, &p.app, 1);
    // Time for the round on the first organization to end.
    let early = tokio::time::timeout(HELD, stream.next()).await;
    assert!(early.is_err(), "the session is waited for: {early:?}");
    p.move_to(&target).await;
    until(EVENTUALLY, "its root names the target", || {
        node.sys(|s| s.apps.records[&p.app].org == target)
    })
    .await;
    if arrived {
        until(EVENTUALLY, "its target's group has the app", || {
            node.sys_org(&target, |s| s.apps.records.contains_key(&p.app))
        })
        .await;
        held_target = Some(behind_a_removal(&mut p, &target).await);
    }
    tokio::time::sleep_until((began + node.config.read_wait * 3 / 4).into()).await;
    drop(session);
    let sent = next(&mut stream).await;
    let took = began.elapsed();
    drop(held_target);
    assert_eq!(sent, None, "judged where it is now");
    assert!(took < node.config.read_wait * 3 / 2, "waited {took:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_moved_while_the_session_is_waited_for_is_judged_where_it_is() {
    a_moved_app_is_judged_where_it_is(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_arrived_where_this_node_is_behind_is_waited_for_there() {
    a_moved_app_is_judged_where_it_is(true).await;
}

/// A grant taken away counts though root's mirror of the app still shows it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_grant_taken_away_ends_the_stream_though_roots_mirror_shows_it() {
    let p = placed(0).await;
    let mut stream = presence(&p.bob, &p.app).await;
    let node = Arc::clone(p.node(p.entry));
    p.hold_mirrors(true);
    let _ok = p.alice.apps().access(&p.app, vec![]).await.unwrap();
    publish_on(&node, &p.app, 1);
    assert_eq!(next(&mut stream).await, None);
    assert!(!node.sys(|s| s.apps.records[&p.app].access.0.is_empty()));
    p.hold_mirrors(false);
}

/// Once the app's organization let it go, its stream ends where the node cannot see where it went,
/// though root's record still shows the grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stream_ends_while_its_node_cannot_see_where_its_app_moved() {
    // The move ends well before the wait for the session does.
    let mut p = Placed::start_with(patient, 0, "team-space", Reach::Org, "member").await;
    let target = another_org(&mut p).await;
    let features = p
        .node(p.entry)
        .require_features(&[Feature::CarriedStandings]);
    features.await.unwrap();
    let group = session_led_elsewhere(&mut p).await;
    let mut stream = presence(&p.bob, &p.app).await;
    let node = Arc::clone(p.node(p.entry));
    let session = hold_session(&p, group).await;
    publish_on(&node, &p.app, 1);
    let early = tokio::time::timeout(HELD, stream.next()).await;
    assert!(early.is_err(), "the session is waited for: {early:?}");
    let moving = p.lagging(&target, Lag::LetGo).await;
    // `lagging` waits for the leader only.
    until(EVENTUALLY, "the node applied that the app left", || {
        node.sys_org(&p.org, |s| s.apps.in_use(&p.app).is_none())
    })
    .await;
    drop(session);
    assert_eq!(next(&mut stream).await, None);
    assert!(!node.sys(|s| s.apps.records[&p.app].access.0.is_empty()));
    moving.ends().await;
}

/// The stream of an app whose organization is deleted ends at its next change.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_deleted_organization_ends_the_streams_of_its_apps() {
    let mut p = placed(0).await;
    let mut stream = presence(&p.bob, &p.app).await;
    let node = Arc::clone(p.node(p.entry));
    let org = node.sys(|s| s.apps.records[&p.app].org.clone());
    let _deleted = p.alice.orgs().delete(&org, Some(&mut p.a)).await.unwrap();
    publish_on(&node, &p.app, 1);
    assert_eq!(next(&mut stream).await, None);
}

/// A presence stream that falls behind goes on from a snapshot, sent once it is judged.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_presence_stream_that_falls_behind_goes_on_from_a_judged_snapshot() {
    let mut p = Placed::start_with(patient, 0, "team-space", Reach::Org, "member").await;
    let mut stream = presence(&p.bob, &p.app).await;
    let node = Arc::clone(p.node(p.entry));
    let held = p.hold_org(p.entry);
    p.team_row("readOnly").await;
    publish_on(&node, &p.app, 1);
    tokio::time::sleep(HELD).await;
    for seq in 2..=600 {
        publish_on(&node, &p.app, seq);
    }
    // The first change waits for the organization's group alone, the snapshot for root too.
    let held_root = Held::new(&node, SYSTEM_GROUP);
    let _org = new_org(&p.alice, "Later").await;
    drop(held);
    assert_eq!(next(&mut stream).await.unwrap().1, "presence");
    silent(&mut stream).await;
    drop(held_root);
    let (_, kind, now) = next(&mut stream).await.unwrap();
    assert_eq!(kind, "snapshot");
    assert_eq!(now[0]["state"], format!("{:02x}", 600));
}

/// Alice's organization with Bob in it, and an app of it.
async fn organization(
    alice: &Client,
    a: &mut SoftAuthenticator,
    bob: &Client,
    name: &str,
    bundle: &str,
) -> (String, String) {
    let org = new_org(alice, name).await;
    join_org(alice, a, bob, &org, "member").await;
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "bundle": bundle, "org": org }),
        ))
        .await
        .unwrap()
        .app_id;
    (org, app)
}

async fn team_space(alice: &Client) -> String {
    let bundle = common::component("team-space");
    alice.packages().bundle_put(bundle).await.unwrap().hash
}

/// The leader of the organization's group dies, and an event arrives before another is elected:
/// the open stream waits for the new one, with a node's own waits, and sends it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_event_stream_stays_open_over_an_election_of_the_organizations_group() {
    let as_deployed = calimero_log::Config::default();
    let mut c = common::Cluster::start_with(3, |cfg| {
        cfg.raft.heartbeat_ms = as_deployed.heartbeat_ms;
        cfg.raft.election_min_ms = as_deployed.election_min_ms;
        cfg.raft.election_max_ms = as_deployed.election_max_ms;
    })
    .await;
    let (alice, mut a) = common::signed_up(&c, 0, "alice").await;
    let (bob, mut b) = common::signed_up(&c, 0, "bob").await;
    let bundle = team_space(&alice).await;
    let node = |c: &common::Cluster, i: usize| Arc::clone(&c.nodes[i].as_ref().unwrap().node);
    let mut apart = None;
    for _ in 0..12 {
        let (org, app) = organization(&alice, &mut a, &bob, "Acme", &bundle).await;
        let leaders = found(EVENTUALLY, "both groups have a leader", || {
            let leads = |i: &usize| node(&c, *i).hosted(&app).unwrap().status().is_leader;
            let of_app = (0..3).find(leads)?;
            Some(((0..3).find(|i| node(&c, *i).leads_org(&org))?, of_app))
        })
        .await;
        if leaders.0 != leaders.1 {
            apart = Some((org, app, leaders));
            break;
        }
    }
    let (org, app, (leader, of_app)) = apart.expect("an app led by another node");
    let account = id_of(&alice.auth().me().await.map(wire).unwrap(), "accountId");
    let here = 3 - leader - of_app;
    let bob = c.client(here);
    let _s = bob.sign_in(&mut b).await.unwrap();
    let mut stream = events(&bob, &app, 0).await;
    let runs = node(&c, of_app);
    // As a gate that judged Alice just before the leader died hands it over.
    let told = CallRequest {
        sys_index: Some(runs.system.applied()),
        org_index: Some(OrgIndex {
            group: runs.sys(|s| s.tenant_groups[&org]),
            index: runs.tenant_status(&org).unwrap().applied,
        }),
        ..CallRequest::new(
            app,
            "announce".into(),
            json!({ "text": "said" }),
            Caller::Account { account },
        )
    };

    c.crash(leader).await;
    let out = runs.call_component(&told).await.unwrap();
    assert!(out.error.is_null(), "{:?}", out.error);
    assert!(!(0..3).any(|i| i != leader && node(&c, i).leads_org(&org)));
    let (_, _, event) = next(&mut stream).await.expect("the stream stays open");
    assert_eq!(event["text"], "said");
}

/// A group without a leader ends its own streams and holds up no other organization's.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_without_a_leader_holds_up_no_other_organization() {
    let c = common::Cluster::start(3).await;
    let (alice, mut a) = common::signed_up(&c, 0, "alice").await;
    let (bob, _b) = common::signed_up(&c, 0, "bob").await;
    let bundle = team_space(&alice).await;
    let (stuck_org, stuck_app) = organization(&alice, &mut a, &bob, "Stuck", &bundle).await;
    let (_, app) = organization(&alice, &mut a, &bob, "Acme", &bundle).await;
    let mut stuck = presence(&bob, &stuck_app).await;
    let mut other = presence(&bob, &app).await;

    let node = Arc::clone(&c.nodes[0].as_ref().unwrap().node);
    let group = node.sys(|s| s.tenant_groups[&stuck_org]);
    for url in &c.urls {
        silence_raft(url, group, true);
    }
    // Wait until no node can confirm it leads.
    tokio::time::sleep(Duration::from_millis(c.configs[0].raft.election_max_ms)).await;
    publish_on(&node, &stuck_app, 1);
    let began = Instant::now();
    publish_on(&node, &app, 1);
    assert_eq!(next(&mut other).await.unwrap().1, "presence");
    let took = began.elapsed();
    let ended = next(&mut stuck).await;
    for url in &c.urls {
        silence_raft(url, group, false);
    }
    assert!(took < node.config.read_wait / 2, "waited {took:?}");
    assert_eq!(ended, None, "nothing confirms who may hear it");
}
