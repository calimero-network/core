//! The control plane sharded by tenant, end to end: each organization's apps
//! live on its own tenant group (allocated from its own block of group ids),
//! root mirrors them for its machinery, and a move between organizations hands
//! an app from one tenant to the other with its data
//! ([design note](https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md),
//! "The `Apps` flip: tenants authoritative, root mirrors").
//!

use std::sync::Arc;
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
    let hold = |leader: usize, on: bool| {
        for i in (0..3).filter(|i| *i != leader) {
            calimero_node::testing::hold_raft(&c.urls[i], group, on);
        }
    };
    // The log's end on every node, once each applied all of it.
    let level = || {
        let end = |i: usize| {
            let s = node(i).tenant_status(&doomed)?;
            s.last_log.filter(|last| s.applied == *last)
        };
        end(0).filter(|last| (1..3).all(|i| end(i) == Some(*last)))
    };
    let (leader, before) = poll_eventually(
        EVENTUALLY,
        "the tenant's nodes are level, their followers held",
        || async {
            let leader = (0..3).find(|i| settled(*i)).ok_or("no settled leader")?;
            hold(leader, true);
            // A follower that missed an entry as it was held would never get it, and answer `503`.
            level().map(|last| (leader, last)).ok_or_else(|| {
                hold(leader, false);
                "not level"
            })
        },
    )
    .await;
    // A sign-in changes the member's account at root: the leader copies it into the tenant.
    let _s = alice.sign_in(&mut pk).await.unwrap();
    poll_eventually(
        EVENTUALLY,
        "the leader's tenant write is proposed and stuck",
        || async {
            let s = node(leader).tenant_status(&doomed).unwrap();
            if s.last_log > Some(before) && s.applied < s.last_log.unwrap_or(0) {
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

/// Stop node `i` and check that it let its store go within `STOP_WAIT`: `Running::stop` answers
/// once the store is closed, or after `STOP_WAIT` when something still holds the node (a pass or
/// a task waiting on the wedged group).
async fn stop_releases_the_store(c: &mut Cluster, i: usize) {
    let started = tokio::time::Instant::now();
    c.stop(i).await;
    let took = started.elapsed();
    assert!(
        took < calimero_node::STOP_WAIT,
        "node {i} held its store {took:?} past its stop"
    );
}

/// A group whose leader cannot commit holds up its node's reconcile no longer than its bound,
/// whatever the group's family: within 2 × `SYSTEM_WRITE_TIMEOUT` of the stuck
/// write, the next organization is hosted on every node, and the stuck leader's stop lets its
/// store go within `STOP_WAIT`.
const PASS_GOES_ON_WITHIN: Duration = Duration::from_secs(2 * SYSTEM_WRITE_TIMEOUT.as_secs());

/// The tenant family ([`wedged_tenant_leader`]).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_wedged_tenant_group_holds_up_no_other_reconcile_work_and_no_stop() {
    let (mut c, alice, _pk, _org, leader) = wedged_tenant_leader().await;
    next_org_is_hosted_everywhere(&c, &alice, PASS_GOES_ON_WITHIN).await;
    stop_releases_the_store(&mut c, leader).await;
}

/// Every node of `c` supports this build's version again, and each holds root's record of it.
pub(crate) async fn raise_cluster_version(c: &Cluster) {
    for url in &c.urls {
        calimero_node::testing::advertise_cluster_version(url, None);
    }
    let supported = calimero_node::system::cluster_version::supported();
    let nodes = || c.nodes.iter().flatten().map(|r| &r.node);
    let raised = || nodes().all(|n| n.sys(|s| s.cluster_version.as_deref() == Some(supported)));
    for _ in 0..200 {
        if raised() {
            break;
        }
        for node in nodes() {
            let _pass = node.raise_cluster_version_once().await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(raised(), "root never logged the cluster version");
}

/// The session family: a session group's leader whose followers refuse its Raft messages is
/// handed a write by the reconcile pass (root's cluster version rose, as in a rolling upgrade,
/// so the group's marks lag), which cannot commit. The pass joins every session group's
/// tending, so before the bound it waited for good, and with it app hosting and every tenant.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_wedged_session_group_holds_up_no_other_reconcile_work_and_no_stop() {
    const BEFORE: &str = "1.0.0";
    let mut c = Cluster::start_with(3, |cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(BEFORE));
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let ids = calimero_node::Node::session_group_ids();
    let node = |c: &Cluster, i: usize| Arc::clone(&c.nodes[i].as_ref().unwrap().node);
    // A session group led by a node with all three voters, level.
    let (k, leader) = crate::harness::poll::found(EVENTUALLY, "a settled session leader", || {
        (0..u32::try_from(ids.len()).unwrap()).find_map(|k| {
            (0..3).find_map(|i| {
                let st = node(&c, i).session_status(k)?;
                (st.is_leader && st.voters.len() == 3 && st.applied == st.last_log.unwrap_or(0))
                    .then_some((k, i))
            })
        })
    })
    .await;
    let group = ids[k as usize];
    for i in (0..3).filter(|i| *i != leader) {
        calimero_node::testing::hold_raft(&c.urls[i], group, true);
    }
    let before = node(&c, leader).session_status(k).unwrap().last_log;
    // Every node supports this build's version again: root logs it, and the session group's
    // marks now lag root's.
    raise_cluster_version(&c).await;
    poll_eventually(
        EVENTUALLY,
        "the session leader's marks write is proposed and stuck",
        || {
            let s = node(&c, leader).session_status(k).unwrap();
            async move {
                if s.last_log > before && s.applied < s.last_log.unwrap_or(0) {
                    Ok(())
                } else {
                    Err(s)
                }
            }
        },
    )
    .await;
    next_org_is_hosted_everywhere(&c, &alice, PASS_GOES_ON_WITHIN).await;
    stop_releases_the_store(&mut c, leader).await;
}

/// The app family: an app group's leader whose followers refuse its Raft messages proposes the
/// app's `init` from the reconcile pass's per-app loop, which cannot commit. The loop awaited it
/// with no bound, so every app after it, the session groups and the tenants waited for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_wedged_app_group_holds_up_no_other_reconcile_work_and_no_stop() {
    let mut c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let acme = org(&alice, "Acme").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let _ = alice
        .packages()
        .upload(
            mpk_declaring(PACKAGE, "0.1.0", &kv_wasm(), &publisher, &[]),
            Some(&acme),
        )
        .await
        .unwrap();
    let node = |c: &Cluster, i: usize| Arc::clone(&c.nodes[i].as_ref().unwrap().node);
    // Each node's first prepare of the bundle (the init's, on the app's leader) takes a while,
    // so the test holds the followers between the leader's election and its init.
    for (i, url) in c.urls.iter().enumerate() {
        calimero_node::testing::slow_prepares(url, Duration::from_secs(1));
        node(&c, i).set_app_start_wait(Duration::from_millis(500));
    }
    let _created = alice
        .apps()
        .create(typed(
            json!({ "name": "kv", "package": PACKAGE, "org": acme }),
        ))
        .await;
    let app = crate::harness::poll::found(EVENTUALLY, "the app is recorded", || {
        node(&c, 0).sys(|s| {
            s.apps
                .records
                .values()
                .find(|a| a.org == acme)
                .map(|a| a.app_id.clone())
        })
    })
    .await;
    let (leader, group) = crate::harness::poll::found(
        EVENTUALLY,
        "the app group has a leader that has not initialized it",
        || {
            (0..3).find_map(|i| {
                let g = node(&c, i).hosted(&app)?;
                let st = g.status();
                (st.is_leader && st.voters.len() == 3 && !g.read_local(|m, _| m.state.initialized))
                    .then_some((i, g.id()))
            })
        },
    )
    .await;
    for i in (0..3).filter(|i| *i != leader) {
        calimero_node::testing::hold_raft(&c.urls[i], group, true);
    }
    for url in &c.urls {
        calimero_node::testing::slow_prepares(url, Duration::ZERO);
    }
    poll_eventually(
        EVENTUALLY,
        "the leader's init is proposed and stuck",
        || {
            let s = node(&c, leader).hosted(&app).unwrap().status();
            async move {
                if s.applied < s.last_log.unwrap_or(0) {
                    Ok(())
                } else {
                    Err(s)
                }
            }
        },
    )
    .await;
    next_org_is_hosted_everywhere(&c, &alice, PASS_GOES_ON_WITHIN).await;
    stop_releases_the_store(&mut c, leader).await;
}
