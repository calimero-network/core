//! Whether a state is proven, and where a log ends, asked over the peers' own route.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use calimero_node::node::digests::{DigestsAnswer, DigestsAsk, DIGEST_GROUPS_PER_ASK};
use calimero_node::node::proof::{Outcome, Proof};
use calimero_node::node::{Node, SYSTEM_GROUP};

use super::removal::three_voters_and_a_learner;
use super::*;

fn node(c: &Cluster, i: usize) -> Arc<Node> {
    Arc::clone(&c.nodes[i].as_ref().unwrap().node)
}

/// Wait until `node` finds a state of `group` proven, at `from` or later, by all of `agreed`.
async fn proven(node: &Node, group: u64, after: Option<u64>, from: u64, agreed: &[u64]) -> Proof {
    let agreed: BTreeSet<u64> = agreed.iter().copied().collect();
    harness::poll::eventually(harness::poll::EVENTUALLY, "the state is proven", || async {
        match node.prove_groups(&[(group, after)]).await.remove(&group) {
            Some(Outcome::Proven(p)) if p.at.index >= from && p.agreed == agreed => Ok(p),
            other => Err(other),
        }
    })
    .await
}

/// The asker is a follower: it learns where the log ends from the leader.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_apps_state_is_proven_after_writes_while_a_majority_answers() {
    let mut c = Cluster::start_dense(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _ctx) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    for i in 0..20 {
        set_through(&alice, &app, &format!("k{i}"), "v")
            .await
            .unwrap();
    }
    let leader = c.app_leader(&app).unwrap();
    let written = node(&c, leader).hosted(&app).unwrap();
    let (group, last) = (written.id(), written.status().last_log.unwrap());
    let [asker, other] = [1, 2].map(|n| (leader + n) % 3);
    let asks = node(&c, asker);

    harness::poll::eventually(
        harness::poll::EVENTUALLY,
        "the leader says the end",
        || async {
            let end = asks.ends_of(&[group]).await[&group];
            if end.is_some_and(|l| l.index >= last) {
                Ok(())
            } else {
                Err(end)
            }
        },
    )
    .await;
    let proof = proven(&asks, group, None, last, &[1, 2, 3]).await;
    assert_eq!(proof.voters, [BTreeSet::from([1, 2, 3])]);
    // A group this node does not host is neither proven nor known.
    assert_eq!(asks.prove_groups(&[(99, None)]).await[&99], Outcome::NotYet);
    assert_eq!(asks.ends_of(&[99]).await[&99], None);

    c.stop(other).await;
    let two = [leader as u64 + 1, asker as u64 + 1];
    let _proof = proven(&asks, group, Some(proof.at.index), last, &two).await;
    c.stop(leader).await;
    let alone = asks.prove_groups(&[(group, Some(proof.at.index))]).await;
    assert_eq!(alone[&group], Outcome::NotYet);
    assert_eq!(asks.ends_of(&[group]).await[&group], None);
}

/// The learner of the system group is not among those that prove its state, and proves none itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_learner_proves_no_state() {
    let (c, leader) = three_voters_and_a_learner().await;
    let lead = node(&c, leader as usize - 1);
    let status = lead.system.status();
    let [learner] = status.learners[..] else {
        panic!("{status:?}");
    };
    let proof = proven(&lead, SYSTEM_GROUP, None, 1, &status.voters).await;
    assert_eq!(proof.voters, [status.voters.iter().copied().collect()]);
    let asks = node(&c, learner as usize - 1);
    let own = asks.prove_groups(&[(SYSTEM_GROUP, None)]).await;
    assert_eq!(own[&SYSTEM_GROUP], Outcome::NotYet);
}

/// Over the peers' route: a learner is told, the same node is not once it left the group, and what is
/// past a limit is refused on either side.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_left_a_group_is_told_nothing_of_it() {
    let (c, leader) = three_voters_and_a_learner().await;
    let lead = node(&c, leader as usize - 1);
    let learner = lead.system.status().learners[0];
    let asks = node(&c, learner as usize - 1);
    let addr = asks.sys(|s| s.fleet.nodes[&leader].addr.clone());
    let ask = |groups: std::ops::Range<u64>, after: std::ops::Range<u64>| DigestsAsk {
        groups: groups.collect(),
        after: after.map(|g| (g, 0)).collect::<BTreeMap<_, _>>(),
    };
    let system = SYSTEM_GROUP..SYSTEM_GROUP + 1;
    let route = "internal/digests";
    let said = async |ask: DigestsAsk| -> DigestsAnswer {
        let answer = asks.peer_post(&addr, route, &ask).await.unwrap();
        serde_json::from_value(answer).unwrap()
    };
    for after in [0..0, system.clone()] {
        let told = said(ask(system.clone(), after)).await;
        assert!(told.groups.contains_key(&SYSTEM_GROUP), "{told:?}");
    }
    let most = DIGEST_GROUPS_PER_ASK as u64;
    let _within = said(ask(0..most, 0..most)).await;
    for past in [ask(0..most + 1, 0..0), ask(0..1, 0..most + 1)] {
        let e = asks.peer_post(&addr, route, &past).await.unwrap_err();
        assert!(e.to_string().contains("too many groups"), "{e}");
    }
    let whole = ask(system.clone(), 0..0);
    let short = asks.peer_post_at_most(&addr, route, &whole, 10).await;
    assert!(short.is_err(), "{short:?}");

    let gone = BTreeSet::from([learner]);
    let within = calimero_log::testing::soon();
    lead.system.remove_learners(gone, within).await.unwrap();
    assert!(lead.system.status().learners.is_empty());
    for after in [0..0, system.clone()] {
        let told = said(ask(system.clone(), after)).await;
        assert!(told.groups.is_empty(), "{told:?}");
    }
}
