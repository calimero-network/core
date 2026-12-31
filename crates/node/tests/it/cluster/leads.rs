//! What becomes of the groups a node leads as it stops
//! ([Handing leadership on](https://calimero-network.github.io/core/protocol/replication/#handing-leadership-on)).

use std::collections::BTreeSet;
use std::time::Instant;

use calimero_node::testing;

use super::removal::{at, others};
use super::*;

const AT_ONCE: usize = 4; // Groups handed on at a time where a test has many
const HAND_OVER: Duration = Duration::from_millis(3_500); // its 3 s, and what a busy machine adds

/// Three nodes, the system group's leader leading `count` apps too: that node, the apps and their
/// owner's client there. A stopping node sends heartbeats until its groups end, so no election is due
/// before that: a group that another node leads right after the stop was handed on.
async fn leading(count: usize) -> (Cluster, u64, Client, Vec<String>) {
    leading_at(200, count).await
}

/// [`leading`] with a heartbeat every `heartbeat_ms`.
async fn leading_at(heartbeat_ms: u64, count: usize) -> (Cluster, u64, Client, Vec<String>) {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): every group votes on the three nodes.
    let c = Cluster::start_dense_with(3, |cfg| cfg.raft.heartbeat_ms = heartbeat_ms).await;
    let leader = system_leader(&c).await as u64 + 1;
    let lead = at(&c, leader);
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    crate::common::set_app_cap(&ops(&c).await, 1_000).await;
    let org = crate::common::home_org(&alice).await;
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let made = (0..count).map(|i| {
        let app = typed(json!({ "name": format!("many{i}"), "bundle": &bundle, "org": &org }));
        let apps = alice.apps();
        async move { apps.create(app).await.unwrap().app_id }
    });
    let apps = futures_util::stream::iter(made).buffer_unordered(16);
    let apps: Vec<String> = apps.collect().await;
    // An app starts under any of the nodes: the others hand theirs to this one.
    let leads = |n: &calimero_node::Node, app: &str| n.hosted(app).filter(|g| g.status().is_leader);
    harness::poll::eventually(harness::poll::EVENTUALLY, "it leads every app", || async {
        for n in others(&c, leader) {
            for group in apps.iter().filter_map(|app| leads(&n, app)) {
                let asked = group.hand_lead_to(leader).await;
                asked.map_err(|e| e.to_string())?;
            }
        }
        let led = apps.iter().filter(|app| leads(&lead, app).is_some());
        let led = led.count();
        (led == count)
            .then_some(())
            .ok_or(format!("{led} of {count}"))
    })
    .await;
    let there = c.client(leader as usize - 1);
    there.use_session(alice.session().await.unwrap()).await;
    drop(lead);
    (c, leader, there, apps)
}

fn led_by_others(c: &Cluster) -> BTreeSet<u64> {
    others(c, 0).iter().flat_map(|n| n.groups_led()).collect()
}

/// Stops node `id`, and answers the groups it led and how long it handed them on.
async fn stop(c: &mut Cluster, id: u64) -> (BTreeSet<u64>, Duration) {
    let led = at(c, id).groups_led();
    let url = at(c, id).config.public_url.clone();
    // Shown where a test ends at its time limit: a slow set-up, or a stop that does not end.
    println!("node {id} stops, leading {} groups", led.len());
    let began = Instant::now();
    c.stop(id as usize - 1).await;
    let took = testing::hand_over_took(&url).unwrap();
    println!(
        "handed on after {took:?}, stopped after {:?}",
        began.elapsed()
    );
    (led, took)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stopping_node_hands_on_every_group_it_leads() {
    let (mut c, leader, _there, _apps) = leading(6).await;
    let (led, took) = stop(&mut c, leader).await;
    assert!(led.len() > 1 && took < HAND_OVER, "{led:?} {took:?}");
    harness::poll::until(Duration::from_secs(1), "the others lead them", || {
        led.is_subset(&led_by_others(&c))
    })
    .await;
}

/// The proxy in front of a node may stop first: the node hears nothing from the others any more.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_nobody_reaches_hands_its_groups_on() {
    let (mut c, leader, _there, _apps) = leading(6).await;
    let url = at(&c, leader).config.public_url.clone();
    for group in at(&c, leader).groups_led() {
        testing::silence_raft(&url, group, true);
    }
    let (led, took) = stop(&mut c, leader).await;
    assert!(led.len() > 1 && took < HAND_OVER, "{led:?} {took:?}");
    harness::poll::until(Duration::from_secs(1), "the others lead them", || {
        led.is_subset(&led_by_others(&c))
    })
    .await;
}

/// The first of the voters beside `leader`: the one asked first of two that are equal.
fn first_beside(leader: u64) -> u64 {
    (1..=3).find(|id| *id != leader).unwrap()
}

/// Leaves the voter asked first without the newest entry of the system group, while it still answers
/// its leader. The hold refuses a lead too, so it is only for a group that then gets an entry.
async fn leave_one_behind(c: &Cluster, leader: u64) {
    let behind = first_beside(leader);
    let lead = at(c, leader);
    testing::hold_raft(&at(c, behind).config.public_url, 1, true);
    // A write that founds no group: a new one's first voter may be the node left behind.
    crate::common::set_app_cap(&ops_at(c, leader as usize - 1).await, 999).await;
    let m = lead.system.metrics();
    let holds = m.replication.unwrap()[&behind].map(|l| l.index);
    assert!(holds < m.last_log_index, "{holds:?} {:?}", m.last_log_index);
}

/// A voter that is behind is not waited for where another holds the whole log.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_voter_behind_keeps_no_group_from_being_handed_on() {
    let (mut c, leader, _there, _apps) = leading(6).await;
    leave_one_behind(&c, leader).await;
    let (led, took) = stop(&mut c, leader).await;
    assert!(led.contains(&1), "{led:?}");
    // The share of the first of two voters is half the limit for all of them.
    assert!(took < Duration::from_secs(1), "{took:?}");
    let now = led_by_others(&c);
    assert!(led.is_subset(&now), "led {led:?}, now {now:?}");
}

/// A group that no voter can take uses up its time, and the voter asked first for the system group
/// answers nothing: there is time left to ask the next.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_silent_voter_keeps_the_system_group_from_no_hand_over() {
    // Three rounds with a silent voter outlast the system group's second; half of it is more than one.
    let (mut c, leader, _there, apps) = leading_at(350, 1).await;
    let stuck = at(&c, leader).hosted(&apps[0]).unwrap().id();
    for n in others(&c, leader) {
        // One that hears nothing would stand for election before the stop is over.
        let group = n.hosted_even_empty(&apps[0]).unwrap().raft();
        group.runtime_config().elect(false);
        testing::silence_raft(&n.config.public_url, stuck, true);
    }
    // It is asked first only while it holds as much of the log as the other.
    let first = first_beside(leader);
    let url = at(&c, first).config.public_url.clone();
    let lead = at(&c, leader);
    let holds_all = || {
        let m = lead.system.metrics();
        let holds = m.replication.and_then(|r| r.get(&first).cloned().flatten());
        holds.map(|l| l.index) == m.last_log_index
    };
    harness::poll::until(harness::poll::EVENTUALLY, "it holds the log", holds_all).await;
    let voter = at(&c, first).system.raft();
    voter.runtime_config().elect(false);
    testing::silence_raft(&url, 1, true);
    assert!(holds_all(), "an entry was written since");
    drop(lead);
    let (led, took) = stop(&mut c, leader).await;
    assert!(led.contains(&1) && took < HAND_OVER, "{led:?} {took:?}");
    let now = led_by_others(&c);
    let left: Vec<_> = led.difference(&now).collect();
    assert_eq!(left, [&stuck], "led {led:?}, now {now:?}");
}

/// More groups than are asked at a time, a voter of each behind, all within the one limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stop_with_many_groups_keeps_its_limit() {
    let (mut c, leader, there, apps) = leading(24).await;
    testing::ask_at_once(&at(&c, leader).config.public_url, AT_ONCE);
    leave_one_behind(&c, leader).await;
    let (lead, behind) = (at(&c, leader), at(&c, first_beside(leader)));
    // Written to at their leader: one left behind in the system group judges no caller.
    let written = apps.iter().map(|app| {
        let group = lead.hosted(app).unwrap().id();
        testing::hold_raft(&behind.config.public_url, group, true);
        let args = json!({ "key": "a", "value": "1" });
        let calls = there.apps();
        async move {
            let set = calls.call(app, "set", Some(args), None, None, None);
            set.await.unwrap()
        }
    });
    let written = futures_util::stream::iter(written).buffer_unordered(16);
    let written: Vec<_> = written.collect().await;
    drop((lead, behind));
    let (led, took) = stop(&mut c, leader).await;
    assert!(
        led.len() > written.len() && took < HAND_OVER,
        "{} {took:?}",
        led.len()
    );
    let now = led_by_others(&c);
    let left: Vec<_> = led.difference(&now).collect();
    // A busy machine may leave a few to an election; without the order and the shares it is half.
    let few = led.len() / 4;
    assert!(left.len() < few, "{} of {} left", left.len(), led.len());
}

/// The groups in use are handed on before the quiet ones, which here take up all the time.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stop_hands_on_the_groups_in_use_first() {
    let (mut c, leader, there, apps) = leading(24).await;
    testing::ask_at_once(&at(&c, leader).config.public_url, AT_ONCE);
    let lead = at(&c, leader);
    let group = |app: &String| lead.hosted(app).unwrap().id();
    let (used, idle) = apps.split_at(5); // `idle` holds many more than are asked at once
    let quiet = || idle.iter().all(|app| lead.engine.is_quiet(group(app)));
    harness::poll::until(harness::poll::EVENTUALLY, "they are quiet", quiet).await;
    for n in others(&c, leader) {
        for app in idle {
            testing::silence_raft(&n.config.public_url, group(app), true);
        }
    }
    for app in used {
        let args = json!({ "key": "a", "value": "1" });
        let set = there.apps().call(app, "set", Some(args), None, None, None);
        let _set = set.await.unwrap();
    }
    let used: BTreeSet<u64> = used.iter().map(group).collect();
    // The leader notices on its next tick that a quiet group is in use.
    let awake = || used.iter().all(|g| !lead.engine.is_quiet(*g));
    harness::poll::until(harness::poll::EVENTUALLY, "they are in use", awake).await;
    drop(lead);
    let (_, took) = stop(&mut c, leader).await;
    assert!(took < HAND_OVER, "{took:?}");
    let now = led_by_others(&c);
    assert!(used.is_subset(&now), "used {used:?}, now {now:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn without_a_majority_a_node_stops_at_once() {
    let (mut c, leader, _there, _apps) = leading(1).await;
    for gone in [leader % 3 + 1, (leader + 1) % 3 + 1] {
        c.stop(gone as usize - 1).await;
    }
    let (led, took) = stop(&mut c, leader).await;
    assert!(!led.is_empty());
    assert!(took < Duration::from_secs(1), "{took:?}");
}

/// Two nodes that stop at the same moment end within the limit, and once one is back the groups
/// are led again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn two_nodes_that_stop_at_once_end_and_the_groups_are_led_once_one_is_back() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): every group votes on the three nodes.
    let mut c = Cluster::start_dense(3).await;
    let (alice, _pk) = signed_up(&c, 2, "alice").await;
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let started = Instant::now();
    let (a, b) = (c.nodes[0].take().unwrap(), c.nodes[1].take().unwrap());
    let _stopped = tokio::join!(a.stop(), b.stop());
    assert!(started.elapsed() < Duration::from_secs(5));
    c.restart(0).await;
    harness::poll::until(harness::poll::EVENTUALLY, "the app is led", || {
        let group = at(&c, 3).hosted_even_empty(&app).unwrap().status().group;
        led_by_others(&c).contains(&group) && led_by_others(&c).contains(&1)
    })
    .await;
}

/// The leader keeps sending to a voter that takes connections and answers nothing: its store closes
/// without waiting for those messages.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stop_does_not_wait_for_a_peer_that_does_not_answer() {
    let (mut c, leader, _there, _apps) = leading(1).await;
    let silent = first_beside(leader);
    let listen = at(&c, silent).config.listen;
    c.stop(silent as usize - 1).await;
    let _silent = std::net::TcpListener::bind(listen).unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await; // Several heartbeats to it
    let began = Instant::now();
    let _stopped = stop(&mut c, leader).await;
    let took = began.elapsed();
    assert!(took < calimero_node::STOP_WAIT / 2, "{took:?}");
}

/// A write whose request is open as the node stops still reaches the other voters: it is confirmed
/// under this leader, not under the next one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_write_under_way_at_a_stop_is_confirmed() {
    let (mut c, leader, there, apps) = leading(1).await;
    let app = &apps[0];
    let running = c.nodes[leader as usize - 1].take().unwrap();
    let url = running.node.config.public_url.clone();
    let group = running.node.hosted(app).unwrap();
    let id = group.id();
    let hold = |on| {
        for n in others(&c, leader) {
            testing::hold_raft(&n.config.public_url, id, on);
        }
    };
    hold(true);
    let (before, term) = (group.status().last_log, group.status().term);
    let args = json!({ "key": "a", "value": "1" });
    let calls = there.apps();
    let write = async {
        let answer = calls.call(app, "set", Some(args), None, None, None).await;
        let terms = others(&c, leader).into_iter();
        let terms = terms.map(|n| n.hosted_even_empty(app).unwrap().status().term);
        (answer, terms.max())
    };
    let stopped = async {
        let written = || group.status().last_log > before;
        harness::poll::until(harness::poll::EVENTUALLY, "it is in the log", written).await;
        drop(group);
        let release = async {
            let handed_on = || testing::hand_over_took(&url).is_some();
            harness::poll::until(harness::poll::EVENTUALLY, "the hand-over ended", handed_on).await;
            hold(false);
        };
        let ((), ()) = tokio::join!(running.stop(), release);
    };
    let ((answer, now), ()) = tokio::join!(write, stopped);
    let _set = answer.unwrap();
    assert_eq!(now, Some(term));
}
