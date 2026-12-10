//! Placement across zones, and receipts from the attested replicas that answer.

use super::*;

/// Registers each of `c`'s nodes again with the zone `zones` names for it
/// (`POST /ops/nodes`), and waits until node 0, where the tests create apps,
/// has applied every one.
async fn put_in_zones(c: &Cluster, zones: &[&str]) {
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    for (i, zone) in zones.iter().enumerate() {
        let _ = ops
            .ops()
            .register_node(
                i as u64 + 1,
                &c.urls[i],
                Some(zone),
                None,
                None,
                Some(&harness::operator_sign),
            )
            .await
            .unwrap();
    }
    let node = &c.nodes[0].as_ref().unwrap().node;
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "node 1 applied the zones",
        || {
            node.sys(|s| {
                zones.iter().enumerate().all(|(i, z)| {
                    s.fleet
                        .nodes
                        .get(&(i as u64 + 1))
                        .is_some_and(|n| n.zone == *z)
                })
            })
        },
    )
    .await;
}

/// The replicas `POST /apps` placed a new kv app on, sorted.
async fn placed(cl: &Client, bundle: &str, name: &str) -> Vec<u64> {
    let created = cl
        .apps()
        .create(typed(json!({ "name": name, "bundle": bundle })))
        .await
        .map(wire)
        .unwrap();
    let mut replicas: Vec<u64> = serde_json::from_value(created["replicas"].clone()).unwrap();
    replicas.sort_unstable();
    replicas
}

/// A new app's replicas span as many zones as the cluster has: with nodes in zones a, a, b and
/// c, an app lands on one node of a, the node of b and the node of c, never on both of a. Before,
/// placement took the three least-loaded nodes whatever their zone ([1, 2, 3]: both of a). Every
/// app here is in alice's organization, whose tenant group's voters span the three zones too, so
/// each later app stays on the same three nodes rather than moving to the a node the first left
/// empty: an organization's apps go on its voters before load
/// ([placement](https://calimero-network.github.io/core/protocol/replication/#placement)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_new_app_is_placed_across_zones() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it gives its nodes zones by index and asserts
    // where an app is placed.
    let c = Cluster::start_dense(4).await;
    put_in_zones(&c, &["a", "a", "b", "c"]).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();

    let first = placed(&alice, &bundle, "first").await;
    let in_a = first.iter().filter(|id| **id <= 2).count();
    assert!(
        in_a == 1 && first.contains(&3) && first.contains(&4),
        "one replica in each of a, b and c: {first:?}"
    );
    for name in ["second", "third"] {
        assert_eq!(placed(&alice, &bundle, name).await, first, "{name}");
    }
}

/// Spreading across zones never places a replica on a node whose release the
/// owner has not approved: with zone c's only node on an unapproved release,
/// the app spans a and b and fills its third replica from a again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn placement_across_zones_keeps_to_approved_releases() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it gives its nodes zones and releases by index
    // and asserts where an app is placed.
    let c = Cluster::start_dense_with(4, |cfg| {
        cfg.tee_release = Some(if cfg.node_id == 4 { "2.0.0" } else { "1.0.0" }.into());
    })
    .await;
    put_in_zones(&c, &["a", "a", "b", "c"]).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    assert_eq!(placed(&alice, &bundle, "kv").await, vec![1, 2, 3]);
}

/// A user can check that an answer came from a genuine TEE cluster: every
/// replica of the app attests its receipt key, and each answer carries a
/// receipt signed by one of those keys over that exact result.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn answers_carry_receipts_from_attested_replicas() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _ctx) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let cluster = alice.verify_app_cluster(&app).await.unwrap();
    let keys = &cluster.keys;
    assert_eq!(keys.len(), 3, "every replica attests");

    let call = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "v" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let receipt = call.receipt.clone();
    assert!(receipt.verify(&keys[&receipt.node], &call.result));

    let view = alice
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "k" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    let receipt = view.receipt.clone();
    assert_eq!(receipt.index, view.index);
    assert!(receipt.verify(&keys[&receipt.node], &view.result));
    assert!(!receipt.verify(&keys[&receipt.node], &json!("forged")));
}

/// The voters root records for organization `org`'s tenant group (`group_voters`, else the
/// voters it was founded on), sorted, once node 1 knows three.
async fn org_voters(c: &Cluster, org: &str) -> Vec<u64> {
    let node = &c.nodes[0].as_ref().unwrap().node;
    harness::poll::eventually(
        harness::poll::EVENTUALLY,
        "root names the organization's voters",
        || {
            let voters = node.sys(|s| {
                let g = s.tenant_groups.get(org)?;
                s.group_voters.get(g).or_else(|| s.founding.get(g)).cloned()
            });
            std::future::ready(match voters {
                Some(mut v) if v.len() == 3 => {
                    v.sort_unstable();
                    Ok(v)
                }
                other => Err(format!("{org}: {other:?}")),
            })
        },
    )
    .await
}

/// An organization's first app lands on its tenant group's voters, so the organization is held
/// by those three nodes and no more. On five nodes each organization's voters are three of them,
/// spread by group; placed by load alone, every organization's first app took the least-loaded
/// nodes whatever its voters, and the organization was held by up to six nodes (its voters and
/// its app's replicas)
/// ([organizations on their replicas](https://github.com/calimero-network/core/blob/master/docs/design/organizations-on-their-replicas.md)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_organizations_first_app_lands_on_its_tenant_voters() {
    let c = Cluster::start(5).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    for i in 0..3 {
        let org = alice
            .orgs()
            .create(&format!("Org {i}"), None, None)
            .await
            .unwrap()
            .org_id;
        let voters = org_voters(&c, &org).await;
        let created = alice
            .apps()
            .create(typed(
                json!({ "name": format!("kv{i}"), "bundle": bundle, "org": org }),
            ))
            .await
            .map(wire)
            .unwrap();
        let mut replicas: Vec<u64> = serde_json::from_value(created["replicas"].clone()).unwrap();
        replicas.sort_unstable();
        assert_eq!(replicas, voters, "org {i}'s app is not on its voters");
    }
}
