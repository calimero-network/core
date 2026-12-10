//! The control plane sharded by tenant, end to end: each organization's apps
//! live on its own tenant group (allocated from its own block of group ids),
//! root mirrors them for its machinery, and a move between organizations hands
//! an app from one tenant to the other with its data
//! ([design note](https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md),
//! "The `Apps` flip: tenants authoritative, root mirrors").
//!

use std::time::Duration;

use calimero_client::types::OrgRole;
use calimero_client::Client;
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::node::SYSTEM_WRITE_TIMEOUT;
use serde_json::{json, Value};

use crate::component_cluster::{eventually, mpk_declaring};
use crate::harness::poll::{eventually as poll_eventually, EVENTUALLY};
use crate::harness::{kv_wasm, signed_up, typed, wire, Cluster};

const PACKAGE: &str = "com.calimero.tenant-kv";

async fn org(owner: &Client, name: &str) -> String {
    owner
        .orgs()
        .create(name, None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// An instance of the kv release in `org`, installed for it first.
async fn kv_in(owner: &Client, org: &str) -> String {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let _ = owner
        .packages()
        .upload(
            mpk_declaring(PACKAGE, "0.1.0", &kv_wasm(), &publisher, &[]),
            Some(org),
        )
        .await
        .unwrap();
    owner
        .apps()
        .create(typed(
            json!({ "name": "kv", "package": PACKAGE, "org": org }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn put(cl: &Client, app: &str, key: &str) {
    let _set = cl
        .apps()
        .call(
            app,
            "set",
            Some(json!({ "key": key, "value": format!("{key}-value") })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
}

async fn holds(cl: &Client, app: &str, key: &str) {
    let want = json!(format!("{key}-value"));
    let got = eventually(cl, app, "get", json!({ "key": key }), |v| *v == want).await;
    assert_eq!(got, want, "{app} keeps {key}");
}

/// Which organization each node's tenant of `org` says `app` is in, and
/// root's mirror on node 0.
fn shards(c: &Cluster, org: &str, app: &str) -> (Vec<Option<String>>, Option<String>) {
    let tenants = c
        .nodes
        .iter()
        .flatten()
        .map(|r| r.node.tenant_app_org(org, app))
        .collect();
    let mirror = c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .sys(|s| s.apps.records.get(app).map(|a| a.org.clone()));
    (tenants, mirror)
}

/// Two organizations' apps each live on their own tenant group, in its own
/// block of group ids, mirrored on root; moved from one to the other, an app
/// leaves the first tenant for the second with its data.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn each_organizations_apps_live_on_its_tenant_and_move_with_their_data() {
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let acme = org(&alice, "Acme").await;
    let globex = org(&bob, "Globex").await;
    let a = kv_in(&alice, &acme).await;
    let b = kv_in(&bob, &globex).await;
    put(&alice, &a, "alpha").await;
    put(&bob, &b, "beta").await;
    holds(&alice, &a, "alpha").await;
    holds(&bob, &b, "beta").await;

    let group = |app: &str| {
        c.nodes[0]
            .as_ref()
            .unwrap()
            .node
            .sys(|s| s.apps.records[app].group)
    };
    {
        // Each tenant allocates its apps' groups from its own block.
        let (ga, gb) = (group(&a), group(&b));
        assert!(ga >= 1 << 40 && gb >= 1 << 40, "{ga} {gb}");
        assert!(ga.abs_diff(gb) >= 1 << 32, "{ga} {gb}: one block each");
        // Each app is its own organization's, on its tenant and in root's mirror.
        let in_acme = Some(acme.clone());
        assert_eq!(shards(&c, &acme, &a), (vec![in_acme.clone(); 3], in_acme));
        assert_eq!(shards(&c, &globex, &a).0, vec![None; 3]);
        let in_globex = Some(globex.clone());
        assert_eq!(
            shards(&c, &globex, &b),
            (vec![in_globex.clone(); 3], in_globex)
        );
    }

    // Alice is made an admin of Globex and moves her app there.
    let alice_id = wire(alice.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = bob
        .orgs()
        .set_member(&globex, &alice_id, OrgRole::Admin, Some(&mut bob_pk))
        .await
        .unwrap();
    let moved: Value = alice
        .apps()
        .app_move(&a, &globex, Some(false), Some(&mut alice_pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(moved["org"], json!(globex), "{moved}");
    holds(&alice, &a, "alpha").await;
    {
        let in_globex = Some(globex.clone());
        poll_eventually(EVENTUALLY, "the app is Globex's on every shard", || {
            let got = shards(&c, &globex, &a);
            let gone = shards(&c, &acme, &a).0;
            let want = (vec![in_globex.clone(); 3], in_globex.clone());
            async move {
                if got == want && gone == vec![None; 3] {
                    Ok(())
                } else {
                    Err((got, gone))
                }
            }
        })
        .await;
    }
}

/// A cluster whose tenant leader has a write in flight that cannot commit (its followers refuse
/// the group's Raft messages): returns the cluster, a client, its passkey, the org and the leader.
async fn wedged_tenant_leader() -> (Cluster, Client, SoftAuthenticator, String, usize) {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let account = wire(alice.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let doomed = org(&alice, "Doomed").await;
    let group = node(0).sys(|s| s.tenant_groups[&doomed]);
    // Seeded and level on every node: nothing of the tenant's own is left to write, so the
    // write the leader then proposes is the one this test sets up.
    let settled = |i: usize| {
        node(i).tenant_status(&doomed).is_some_and(|s| {
            s.is_leader && s.voters.len() == 3 && s.applied == s.last_log.unwrap_or(0)
        }) && node(i).tenant_seed(&doomed, &account) == Some((true, true))
    };
    let leader = poll_eventually(EVENTUALLY, "the tenant has a settled leader", || async {
        (0..3).find(|i| settled(*i)).ok_or(())
    })
    .await;
    for i in (0..3).filter(|i| *i != leader) {
        calimero_node::testing::hold_raft(&c.urls[i], group, true);
    }
    let before = node(leader).tenant_status(&doomed).unwrap().last_log;
    // A sign-in changes the member's account at root: the leader copies it into the tenant.
    let _s = alice.sign_in(&mut pk).await.unwrap();
    poll_eventually(
        EVENTUALLY,
        "the leader's tenant write is proposed and stuck",
        || async {
            let s = node(leader).tenant_status(&doomed).unwrap();
            if s.last_log > before && s.applied < s.last_log.unwrap_or(0) {
                Ok(())
            } else {
                Err(s)
            }
        },
    )
    .await;
    (c, alice, pk, doomed, leader)
}

/// Every node hosts the tenant of a newly created organization within `within`.
async fn next_org_is_hosted_everywhere(c: &Cluster, alice: &Client, within: Duration) {
    let next = org(alice, "Next").await;
    poll_eventually(within, "every node hosts the next tenant", || {
        let hosted: Vec<bool> = c
            .nodes
            .iter()
            .map(|n| n.as_ref().unwrap().node.hosts_tenant(&next))
            .collect();
        async move {
            if hosted == [true; 3] {
                Ok(())
            } else {
                Err(hosted)
            }
        }
    })
    .await;
}

/// A tenant leader whose write cannot commit does not stall its node's reconcile for good:
/// the tenant that cannot commit is given up on after `SYSTEM_WRITE_TIMEOUT`, and the next
/// organization is hosted on every node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_tenant_leader_that_cannot_commit_does_not_stall_the_reconcile() {
    let (c, alice, _pk, _org, _leader) = wedged_tenant_leader().await;
    next_org_is_hosted_everywhere(&c, &alice, SYSTEM_WRITE_TIMEOUT + Duration::from_secs(10)).await;
}

/// When the organization is deleted meanwhile, the leader stops waiting at once (the group
/// will never commit) and drops it, well inside `SYSTEM_WRITE_TIMEOUT`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_deleted_organizations_stuck_leader_drops_its_tenant_at_once() {
    let (c, alice, mut pk, doomed, leader) = wedged_tenant_leader().await;
    let _deleted = alice.orgs().delete(&doomed, Some(&mut pk)).await.unwrap();
    next_org_is_hosted_everywhere(&c, &alice, Duration::from_secs(5)).await;
    poll_eventually(
        EVENTUALLY,
        "the leader drops the deleted organization's tenant",
        || {
            let dead = c.nodes[leader].as_ref().unwrap().node.hosts_tenant(&doomed);
            async move {
                if dead {
                    Err(())
                } else {
                    Ok(())
                }
            }
        },
    )
    .await;
}
