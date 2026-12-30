//! Nodes behind on system or organization state do not decide egress for a run or a stream.

use calimero_client::testing::once;

use super::*;
use crate::harness;

/// A node behind on system state does not read the move as not having happened: a stream
/// it would serve on the old epoch is refused until it catches up.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_behind_on_system_state_starts_no_stream_after_a_move() {
    let mut w = open_with(true, |cfg| cfg.read_wait = SHORT_READ_WAIT).await;
    set(&mut w, true).await;
    // The node held back must lead neither organization of the move: it leads the spare, so the
    // next one, the target, is led by another.
    let node = |i: usize| w.c.nodes[i].as_ref().unwrap().node.clone();
    let behind = loop {
        let spare = w.alice.orgs().create("Spare", None, None).await.unwrap();
        let led = || (0..3).find(|i| node(*i).leads_org(&spare.org_id));
        let led = harness::poll::found(harness::poll::EVENTUALLY, "it has a leader", led).await;
        if !node(led).system.status().is_leader && !node(led).leads_org(&w.org) {
            break led;
        }
    };
    assert_eq!(stream(&w, &w.carol[behind]).await.unwrap(), file_bytes());
    let dir = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    let target = s(&w
        .alice
        .orgs()
        .create("Target", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    let group = (0..3).find_map(|i| node(i).sys(|s| s.tenant_groups.get(&target).copied()));
    let mut in_turn = vec![1, 2, 3];
    calimero_node::placement::order_for_leader(&mut in_turn, group.unwrap());
    assert_ne!(in_turn[0], behind as u64 + 1, "it leads the target");
    let _moved = w
        .alice
        .apps()
        .app_move(&w.app, &target, Some(false), Some(&mut w.alice_pk))
        .await
        .unwrap();
    let got = once(stream(&w, &w.carol[behind])).await;
    calimero_log::testing::release_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    let e = got.expect_err("a stream on a node behind the move");
    assert_eq!(e.code(), Some("UNAVAILABLE"), "refused at the gate: {e}");
}

/// A leader whose organization state lags (an entry committed, not applied) cannot tell its
/// system state is caught up: a call there reads no bytes and is not logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_call_on_a_leader_behind_on_organization_state_reads_no_bytes() {
    let mut w = open_with(true, |cfg| cfg.read_wait = SHORT_READ_WAIT).await;
    set(&mut w, true).await;
    let leader = w.c.app_leader(&w.app).unwrap();
    let other = (leader + 1) % 3;
    let client = w.c.client(leader);
    let _s = client.sign_in(&mut w.alice_pk).await;
    assert_eq!(
        read_call(&w, &client).await.unwrap(),
        read_ok(),
        "on, caught up"
    );
    let before = w.c.applied_on(leader, &w.app);
    let (erin, _pk) = signed_up(&w.c, other, "erin").await;
    let token = w
        .alice
        .orgs()
        .invite_create(
            &w.org,
            typed(json!({ "role": "member" })),
            Some(&mut w.alice_pk),
        )
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();

    let node = w.c.nodes[leader].as_ref().unwrap().node.clone();
    let tenant = node.sys(|st| st.tenant_groups[&w.org]);
    let dir = w.c.configs[leader].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, tenant);
    let joining = erin.orgs().invite_redeem(&token);
    let calling = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        // A client retries a call the node did not log, so a read that is refused never answers.
        let call = client.apps().call(
            &w.app,
            "touchFile",
            Some(json!({ "id": w.file })),
            None,
            None,
            None,
        );
        let got = tokio::time::timeout(std::time::Duration::from_millis(1500), call).await;
        let applied = w.c.applied_on(leader, &w.app);
        calimero_log::testing::release_apply(&dir, tenant);
        (got, applied)
    };
    let (joined, (got, applied)) = tokio::join!(joining, calling);
    let _joined = joined.unwrap();
    assert!(got.is_err(), "a call answered on a lagging leader: {got:?}");
    assert_eq!(applied, before, "nothing was logged");
}

/// An admin removed through the leader does not read the switch on a node whose organization
/// state has not applied the removal.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_admin_does_not_read_the_switch_on_a_node_behind_the_removal() {
    let mut w = open(true).await;
    let behind = (0..3)
        .find(|i| {
            let n = &w.c.nodes[*i].as_ref().unwrap().node;
            !n.system.status().is_leader && !n.leads_org(&w.org)
        })
        .unwrap();
    let (dave, mut dave_pk) = signed_up(&w.c, behind, "dave").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "admin", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;
    let dave_id = s(&dave.auth().me().await.map(wire).unwrap()["accountId"]);
    dave.apps().bytes_egress_read(&w.app).await.unwrap();

    let node = w.c.nodes[behind].as_ref().unwrap().node.clone();
    let tenant = node.sys(|st| st.tenant_groups[&w.org]);
    let dir = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, tenant);
    let _gone = w
        .alice
        .orgs()
        .remove_member(&w.org, &dave_id, Some(&mut w.alice_pk))
        .await
        .unwrap();
    let got = dave.apps().bytes_egress_read(&w.app).await;
    calimero_log::testing::release_apply(&dir, tenant);
    let e = got.expect_err("a removed admin on a node behind the removal");
    assert_eq!(e.code(), Some("UNAVAILABLE"), "{e}");
}
