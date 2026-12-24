//! Access to an app is judged on the cluster's latest system state, never on
//! the record a lagging replica held when the request arrived.
//!
//! A follower applies a system entry once the leader's next append reaches
//! it. A request that reaches a follower before that holds the app's record
//! without a grant the leader already committed. `gate` waits for the fresh
//! state, so it must judge on the record that state holds, or the account just
//! granted gets `404 no such app` (the intermittent `release-v2-parity` CI
//! failure in `shared_storage.rs`).
//!
//! The lag is made deterministic: every node's peers reach it through a TCP
//! proxy the test can hold, so the leader's appends to the chosen follower wait
//! while the request is judged there. The follower's own requests (its read
//! index, from the leader) are not held, and clients reach it directly.
//!
//! Builds the component kv fixture `apps/fixture-kv` from this checkout
//! (see `harness/cluster.rs`).

use std::collections::BTreeMap;
use std::time::Duration;

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::{Client, Policy};
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::node::{CallRequest, NOT_REACHED};
use calimero_node::types::Caller;
use calimero_node::{run, Running};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::harness;

use harness::{cluster_name, free_port, kv_wasm, node_config, typed, wire, ORIGIN};

const ELECTION_MIN_MS: u64 = 5_000; // long enough that a held follower never starts an election
const ELECTION_MAX_MS: u64 = 6_000;
const FORM_TIMEOUT: Duration = Duration::from_millis(10 * ELECTION_MAX_MS); // a split vote costs a round

/// Forward `listen` to `upstream`; while `held` is true, bytes towards
/// `upstream` wait. Answers flow back freely.
async fn proxy(listen: TcpListener, upstream: String, held: watch::Receiver<bool>) {
    loop {
        let Ok((inbound, _)) = listen.accept().await else {
            return;
        };
        let upstream = upstream.clone();
        let mut held = held.clone();
        drop(tokio::spawn(async move {
            let Ok(outbound) = TcpStream::connect(&upstream).await else {
                return;
            };
            let (mut in_read, mut in_write) = inbound.into_split();
            let (mut out_read, mut out_write) = outbound.into_split();
            let towards = async move {
                let mut buf = vec![0_u8; 64 * 1024];
                loop {
                    let n = match in_read.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    if held.wait_for(|h| !*h).await.is_err() {
                        break;
                    }
                    if out_write.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            };
            let back = async move {
                let _ = tokio::io::copy(&mut out_read, &mut in_write).await;
            };
            let _ = tokio::join!(towards, back);
        }));
    }
}

struct ProxiedCluster {
    nodes: Vec<Running>,
    /// Each node's own address: what clients connect to.
    direct: Vec<String>,
    /// Holds peers' traffic towards each node.
    hold: Vec<watch::Sender<bool>>,
    _dirs: Vec<tempfile::TempDir>,
}

impl ProxiedCluster {
    async fn start() -> Self {
        Self::start_with(|_| {}).await
    }

    async fn start_with(configure: impl Fn(&mut calimero_node::Config)) -> Self {
        // `free_port` hands the port back before the node binds it, so another
        // test can take it meanwhile: a start that loses that race tries again
        // on other ports, as `Cluster::start_with` does.
        let mut attempt = 0;
        let (nodes, direct, hold, dirs) = loop {
            attempt += 1;
            let mut peers = BTreeMap::new();
            let mut direct = Vec::new();
            let mut hold = Vec::new();
            let mut proxies = Vec::new();
            for id in 1..=3_u64 {
                let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let proxy_port = proxy_listener.local_addr().unwrap().port();
                let node_port = free_port();
                let (tx, rx) = watch::channel(false);
                proxies.push(tokio::spawn(proxy(
                    proxy_listener,
                    format!("127.0.0.1:{node_port}"),
                    rx,
                )));
                let _prev = peers.insert(id, format!("http://127.0.0.1:{proxy_port}/"));
                direct.push(format!("http://127.0.0.1:{node_port}/"));
                hold.push(tx);
            }
            // Its own name, so its own peer secret: a node of another test that
            // a reused port leads to refuses this cluster's Raft messages.
            let name = cluster_name();
            let mut nodes = Vec::new();
            let mut dirs = Vec::new();
            let mut failed = None;
            for id in 1..=3_u64 {
                let dir = tempfile::tempdir().unwrap();
                let mut config = node_config(id, &peers, dir.path());
                config.cluster.clone_from(&name);
                // Peers name the proxy; the node listens on its own port.
                config.listen = url::Url::parse(&direct[id as usize - 1])
                    .unwrap()
                    .socket_addrs(|| None)
                    .unwrap()[0];
                config.raft.election_min_ms = ELECTION_MIN_MS;
                config.raft.election_max_ms = ELECTION_MAX_MS;
                configure(&mut config);
                match run(config).await {
                    Ok(r) => nodes.push(r),
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                }
                dirs.push(dir);
            }
            match failed {
                None => break (nodes, direct, hold, dirs),
                Some(e) if attempt < 3 => {
                    eprintln!("proxied cluster start failed ({e:#}); retrying on other ports");
                    for r in nodes {
                        r.stop().await;
                    }
                    for p in proxies {
                        p.abort();
                    }
                }
                Some(e) => panic!("proxied cluster did not start: {e:#}"),
            }
        };
        let c = Self {
            nodes,
            direct,
            hold,
            _dirs: dirs,
        };
        let deadline = tokio::time::Instant::now() + FORM_TIMEOUT;
        while tokio::time::Instant::now() < deadline {
            if c.nodes
                .iter()
                .all(|r| r.node.sys(|s| s.fleet.nodes.len() == 3))
            {
                return c;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let seen: Vec<String> = c
            .nodes
            .iter()
            .map(|r| {
                let st = r.node.system.status();
                let nodes = r.node.sys(|s| s.fleet.nodes.len());
                format!("nodes {nodes}, term {}, leader {:?}", st.term, st.leader)
            })
            .collect();
        panic!("cluster did not form: {seen:?}");
    }

    fn client(&self, i: usize) -> Client {
        Client::connect(
            &self.direct[i],
            Policy {
                allow_mock: true,
                ..Policy::default()
            },
        )
        .unwrap()
    }

    fn system_leader(&self) -> usize {
        (0..3)
            .find(|i| self.nodes[*i].node.system.status().is_leader)
            .expect("a system leader")
    }

    /// A node that leads neither root nor `org`'s tenant group: holding it holds back no
    /// leader. Their leaders spread over the voters, so the node that leads root need not
    /// lead the organization's group.
    async fn follower_of(&self, org: &str) -> usize {
        let mut found = None;
        crate::harness::poll::until(
            crate::harness::poll::EVENTUALLY,
            "the organization's group has a leader",
            || {
                let leads = |i: usize| {
                    let n = &self.nodes[i].node;
                    n.system.status().is_leader || n.leads_org(org)
                };
                found = (0..3)
                    .any(|i| self.nodes[i].node.leads_org(org))
                    .then(|| (0..3).find(|i| !leads(*i)))
                    .flatten();
                found.is_some()
            },
        )
        .await;
        found.expect("a node that leads neither")
    }
}

async fn signed_up(c: &ProxiedCluster, i: usize, name: &str) -> (Client, SoftAuthenticator) {
    let client = c.client(i);
    let mut pk = SoftAuthenticator::new("localhost", ORIGIN);
    let _s = client.sign_up(&mut pk, name).await.unwrap();
    (client, pk)
}

/// An organization `owner` makes with `who` as a member: an `accounts` list reaches the
/// organization's members (a sign-up makes no organization any more).
async fn shared_org(owner: &Client, pk: &mut SoftAuthenticator, who: &Client) -> String {
    let org = owner
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = owner
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(pk))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = who.orgs().invite_redeem(&token).await.unwrap();
    org
}

/// `k` as `cl` reads it, through a strong view, or the refusal as text.
async fn read_k(cl: &Client, app: &str) -> Result<serde_json::Value, String> {
    cl.apps()
        .view(
            app,
            "get",
            Some(json!({ "key": "k" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .map(|v| v.result)
        .map_err(|e| e.to_string())
}

/// An `anyone` grant admits every signed-in account, a member of the instance's organization
/// or not, and never a caller without an account (`401`).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn anyone_means_any_signed_in_account() {
    let c = ProxiedCluster::start().await;
    let leader = c.system_leader();
    let (alice, _a) = signed_up(&c, leader, "alice").await;
    let (bob, _b) = signed_up(&c, (leader + 1) % 3, "bob").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let make = |name: &'static str, access: serde_json::Value| {
        let alice = &alice;
        let bundle = bundle.clone();
        async move {
            let mut body = json!({ "name": name, "bundle": bundle });
            body.as_object_mut().unwrap().extend(
                access
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone())),
            );
            let app = alice.apps().create(typed(body)).await.map(wire).unwrap()["appId"]
                .as_str()
                .unwrap()
                .to_owned();
            let _set = alice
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
            app
        }
    };
    let app = make("granted", json!({ "grants": [{ "kind": "anyone" }] })).await;
    // Bob is a member of none of alice's organizations: signed in, he is admitted.
    assert_eq!(read_k(&bob, &app).await.unwrap(), json!("v"));
    for i in 0..3 {
        // Refused by the platform's gate, before the app runs.
        let e = read_k(&c.client(i), &app).await.unwrap_err();
        assert!(
            e.starts_with("401") && e.contains("sign in to use this app"),
            "node {i}: {e}"
        );
        let e = c.client(i).apps().get(&app).await.unwrap_err();
        assert!(e.to_string().starts_with("404"), "node {i}: {e}");
    }
    let record = alice.apps().get(&app).await.map(wire).unwrap();
    assert_eq!(record["grants"], json!([{ "kind": "anyone" }]), "{record}");
    assert!(record.get("access").is_none(), "{record}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_grant_is_honoured_by_a_follower_that_has_not_applied_it_yet() {
    let c = ProxiedCluster::start().await;
    let leader = c.system_leader();
    let (alice, mut a) = signed_up(&c, leader, "alice").await;
    let (bob, mut b) = signed_up(&c, leader, "bob").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let org = shared_org(&alice, &mut a, &bob).await;
    let follower = c.follower_of(&org).await;
    let bob = c.client(follower);
    let _s = bob.sign_in(&mut b).await.unwrap();
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let created = alice
        .apps()
        .create(typed(json!({
            "name": "kv", "bundle": bundle, "org": org, "grants": [],
        })))
        .await
        .map(wire)
        .unwrap();
    let app = created["appId"].as_str().unwrap().to_owned();
    // The follower holds the app's record before its appends are held.
    let follower_node = &c.nodes[follower].node;
    let _record = follower_node.app(&app).await.unwrap();

    // Hold the leader's appends to the follower, then grant Bob through the
    // leader: the other follower's ack commits it.
    c.hold[follower].send_replace(true);
    let _ok = alice
        .apps()
        .access(
            &app,
            vec![typed(json!({ "kind": "account", "account": bob_id }))],
        )
        .await
        .unwrap();
    assert!(
        follower_node.sys(|s| s
            .apps
            .records
            .get(&app)
            .is_some_and(|a| !s.may_reach_self(a, Some(&bob_id)))),
        "the follower must still hold the record without the grant"
    );

    // Bob calls through the follower. The node reads the stale record at once,
    // then waits for the fresh state; the appends are let through meanwhile.
    let call = tokio::spawn({
        let app = app.clone();
        async move {
            bob.apps()
                .view(
                    &app,
                    "get",
                    Some(json!({ "key": "k" })),
                    Some(ViewsRequestConsistency::Strong),
                    None,
                )
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    c.hold[follower].send_replace(false);
    let read = call.await.unwrap();
    assert!(
        read.is_ok(),
        "a grant committed before the request must be honoured: {:?}",
        read.err()
    );
}

/// The other direction: a revocation committed through the leader holds on a
/// follower that has not applied it yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_revocation_holds_on_a_follower_that_has_not_applied_it_yet() {
    let c = ProxiedCluster::start().await;
    let leader = c.system_leader();
    let (alice, mut a) = signed_up(&c, leader, "alice").await;
    let (bob, mut b) = signed_up(&c, leader, "bob").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let org = shared_org(&alice, &mut a, &bob).await;
    let follower = c.follower_of(&org).await;
    let bob = c.client(follower);
    let _s = bob.sign_in(&mut b).await.unwrap();
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let created = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": bundle, "org": org })))
        .await
        .map(wire)
        .unwrap();
    let app = created["appId"].as_str().unwrap().to_owned();
    let _ok = alice
        .apps()
        .access(
            &app,
            vec![typed(json!({ "kind": "account", "account": bob_id }))],
        )
        .await
        .unwrap();
    // Bob reaches the app through the follower once it holds the grant.
    let follower_node = &c.nodes[follower].node;
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the follower holds Bob's grant",
        || {
            follower_node.sys(|s| {
                s.apps
                    .records
                    .get(&app)
                    .is_some_and(|a| s.may_reach_self(a, Some(&bob_id)))
            })
        },
    )
    .await;
    let read = bob
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "k" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await;
    assert!(read.is_ok(), "granted: {:?}", read.err());

    // Hold the follower, revoke Bob through the leader, call through the follower.
    c.hold[follower].send_replace(true);
    let _ok = alice.apps().access(&app, vec![]).await.unwrap();
    assert!(
        follower_node.sys(|s| s
            .apps
            .records
            .get(&app)
            .is_some_and(|a| s.may_reach_self(a, Some(&bob_id)))),
        "the follower must still hold the record with the grant"
    );
    let call = tokio::spawn({
        let app = app.clone();
        async move {
            bob.apps()
                .view(
                    &app,
                    "get",
                    Some(json!({ "key": "k" })),
                    Some(ViewsRequestConsistency::Strong),
                    None,
                )
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    c.hold[follower].send_replace(false);
    let read = call.await.unwrap();
    let err = read.expect_err("a revocation committed before the request must hold");
    assert_eq!(err.code(), Some("NOT_FOUND"), "{err}");
}

/// A member removed from an organization through the leader no longer reaches the
/// organization's apps through a follower whose tenant group has not applied the removal: the
/// organization's membership lives in its tenant group, so the gate's fresh read must
/// cover that group, not only root.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_removed_from_the_org_does_not_reach_its_app_on_a_follower_behind() {
    let c = ProxiedCluster::start().await;
    let leader = c.system_leader();
    let (alice, mut a) = signed_up(&c, leader, "alice").await;
    let (bob, mut b) = signed_up(&c, leader, "bob").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let org = shared_org(&alice, &mut a, &bob).await;
    let follower = c.follower_of(&org).await;
    let bob = c.client(follower);
    let _s = bob.sign_in(&mut b).await.unwrap();
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let created = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": bundle, "org": org })))
        .await
        .map(wire)
        .unwrap();
    let app = created["appId"].as_str().unwrap().to_owned();
    let _ok = alice
        .apps()
        .access(&app, vec![typed(json!({ "kind": "org" }))])
        .await
        .unwrap();
    let follower_node = &c.nodes[follower].node;
    let member = |n: &calimero_node::Node| {
        n.org_of(&org)
            .is_some_and(|o| o.members.contains_key(bob_id.as_str()))
    };
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the follower holds Bob as a member",
        || member(follower_node),
    )
    .await;
    let read = read_k(&bob, &app).await;
    assert!(read.is_ok(), "a member reaches it: {read:?}");

    // Hold the follower's applies of the tenant group only (root goes on), remove Bob
    // through the leader, read through the follower.
    let dir = follower_node.config.data_dir.clone();
    let tenant = follower_node.sys(|s| s.tenant_groups[&org]);
    calimero_log::testing::hold_apply(&dir, tenant);
    let _ok = alice
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut a))
        .await
        .unwrap();
    assert!(
        member(follower_node),
        "the follower must still hold Bob as a member"
    );
    let call = tokio::spawn({
        let app = app.clone();
        async move { read_k(&bob, &app).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    calimero_log::testing::release_apply(&dir, tenant);
    let read = call.await.unwrap();
    assert!(
        read.is_err(),
        "a removal committed before the request must hold: {read:?}"
    );
}

/// An account proof naming an organization is judged as of a round begun after the request: an
/// admin demoted through the leader is refused by a follower that had not applied the demotion,
/// before any passkey is asked for.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_demoted_admin_gets_no_org_proof_from_a_follower_behind() {
    use calimero_client::types::OrgRole;
    use calimero_node::types::OrgRole as Role;

    let c = ProxiedCluster::start().await;
    let leader = c.system_leader();
    let (alice, mut a) = signed_up(&c, leader, "alice").await;
    let (bob, mut b) = signed_up(&c, leader, "bob").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let org = shared_org(&alice, &mut a, &bob).await;
    let _ok = alice
        .orgs()
        .set_member(&org, &bob_id, OrgRole::Admin, Some(&mut a))
        .await
        .unwrap();
    let follower = c.follower_of(&org).await;
    let bob = c.client(follower);
    let _s = bob.sign_in(&mut b).await.unwrap();
    let follower_node = &c.nodes[follower].node;
    let admin =
        |n: &calimero_node::Node| n.org_of(&org).and_then(|o| o.role(&bob_id)) == Some(Role::Admin);
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the follower holds Bob as an admin",
        || admin(follower_node),
    )
    .await;

    let dir = follower_node.config.data_dir.clone();
    let tenant = follower_node.sys(|s| s.tenant_groups[&org]);
    calimero_log::testing::hold_apply(&dir, tenant);
    let _ok = alice
        .orgs()
        .set_member(&org, &bob_id, OrgRole::Member, Some(&mut a))
        .await
        .unwrap();
    assert!(
        admin(follower_node),
        "the follower must still hold Bob as an admin"
    );
    let call = tokio::spawn({
        let org = org.clone();
        async move {
            bob.auth()
                .account_proof_prove("4f2b9c0d1e3a5b7c9d0e1f2a3b4c5d6e", "mdma", Some(&org), None)
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    calimero_log::testing::release_apply(&dir, tenant);
    let e = call.await.unwrap().unwrap_err();
    assert!(
        matches!(e, calimero_client::Error::Api { status: 403, .. }),
        "a demotion committed before the request must hold: {e}"
    );
}

/// The owner and admin checks a route makes after `gate` (`manages_app`,
/// `may_handle_files`, `read_only_in`) judge the app record as of `gate`'s read-index
/// round, not a copy the handler read before it, so a follower behind never judges by the
/// owner and organization the record held earlier. Here Bob hands his app to Alice
/// through the leader while the follower serving his next request has not applied it:
/// he must not still read its xcalls (owner or admin only) as its owner.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_former_owner_does_not_manage_the_app_on_a_follower_behind_the_transfer() {
    let c = ProxiedCluster::start().await;
    let leader = c.system_leader();
    let (alice, mut a) = signed_up(&c, leader, "alice").await;
    let (bob, mut b) = signed_up(&c, leader, "bob").await;
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let org = shared_org(&alice, &mut a, &bob).await;
    let follower = c.follower_of(&org).await;
    let bob = c.client(follower);
    let _s = bob.sign_in(&mut b).await.unwrap();
    let bob_account = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    // `CREATE_APP`: Bob, a plain member, makes the app and owns it.
    let _ok = alice
        .orgs()
        .capabilities(&org, 1, Some(&bob_account), None, Some(&mut a))
        .await
        .unwrap();
    let bundle = bob
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = bob
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": bundle, "org": org })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ok = bob
        .apps()
        .access(&app, vec![typed(json!({ "kind": "org" }))])
        .await
        .unwrap();
    let xcalls = bob.apps().xcalls(&app, None, None).await;
    assert!(xcalls.is_ok(), "the owner reads them: {:?}", xcalls.err());

    // Hold the follower; Bob hands the app to Alice through the leader.
    let bob_on_leader = c.client(leader);
    let _s = bob_on_leader.sign_in(&mut b).await.unwrap();
    let follower_node = &c.nodes[follower].node;
    let applied =
        |n: &calimero_node::Node| n.sys(|s| s.apps.records.get(&app).map(|r| r.owner.clone()));
    assert_eq!(applied(follower_node), Some(bob_account.clone()));
    c.hold[follower].send_replace(true);
    bob_on_leader
        .apps()
        .transfer(&app, &alice_id, Some(&mut b))
        .await
        .unwrap();
    assert_eq!(
        applied(follower_node),
        Some(bob_account),
        "the follower must still hold Bob as the owner"
    );
    let read = tokio::spawn({
        let app = app.clone();
        async move { bob.apps().xcalls(&app, None, None).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    c.hold[follower].send_replace(false);
    let read = read.await.unwrap();
    let err = read.expect_err("a transfer committed before the request must hold");
    assert_eq!(err.code(), Some("FORBIDDEN"), "{err}");
}

/// `GET /apps/{app}` answers the record as of its tenant group's read-index round, not a
/// copy it read before that round: here Bob hands his app to Alice through the leader
/// while the follower serving the read has not applied it, and the follower must answer
/// Alice as the owner once it catches up, never Bob.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_follower_behind_the_transfer_answers_the_new_owner() {
    let c = ProxiedCluster::start().await;
    let leader = c.system_leader();
    let (alice, mut a) = signed_up(&c, leader, "alice").await;
    let (bob, mut b) = signed_up(&c, leader, "bob").await;
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let org = shared_org(&alice, &mut a, &bob).await;
    // `CREATE_APP`: Bob, a plain member, makes the app and owns it.
    let _ok = alice
        .orgs()
        .capabilities(&org, 1, Some(&bob_id), None, Some(&mut a))
        .await
        .unwrap();
    let bundle = bob
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = bob
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": bundle, "org": org })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let follower = c.follower_of(&org).await;
    let on_follower = c.client(follower);
    let _s = on_follower.sign_in(&mut b).await.unwrap();
    let follower_node = &c.nodes[follower].node;
    let owner = || async { follower_node.app(&app).await.ok().map(|r| r.owner) };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while owner().await.is_none() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the follower holds the app"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Hold the follower's applies of the tenant group only (root goes on), transfer
    // through the leader, read through the follower.
    let dir = follower_node.config.data_dir.clone();
    let tenant = follower_node.sys(|s| s.tenant_groups[&org]);
    calimero_log::testing::hold_apply(&dir, tenant);
    bob.apps()
        .transfer(&app, &alice_id, Some(&mut b))
        .await
        .unwrap();
    assert_eq!(
        owner().await,
        Some(bob_id),
        "the follower must still hold Bob as the owner"
    );
    let read = tokio::spawn({
        let app = app.clone();
        async move { on_follower.apps().get(&app).await.map(wire) }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    calimero_log::testing::release_apply(&dir, tenant);
    let record = read.await.unwrap().unwrap();
    assert_eq!(record["owner"], json!(alice_id), "{record}");
}

/// `GET /attestation?app=` is in the clear and takes no
/// credential, yet it bound any app's bundle hash, so anyone could learn that a
/// private app exists and which release it runs (`404` against `200`). It now
/// answers as an anonymous `GET /apps/{app}` does: an app reads exactly as an id
/// nobody holds, as no grant admits a caller without an account.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn attestation_names_no_app_an_anonymous_caller_cannot_reach() {
    let c = ProxiedCluster::start().await;
    let leader = c.system_leader();
    let (alice, _a) = signed_up(&c, leader, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let created = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": bundle })))
        .await
        .map(wire)
        .unwrap();
    let app = created["appId"].as_str().unwrap().to_owned();
    let _ok = alice.apps().access(&app, vec![]).await.unwrap();
    let plain = reqwest::Client::new();
    let attest = |i: usize, app: String| {
        let url = format!(
            "{}attestation?nonce={}&app={app}",
            c.direct[i],
            hex::encode([7_u8; 32])
        );
        let plain = plain.clone();
        async move {
            let r = plain.get(url).send().await.unwrap();
            let status = r.status().as_u16();
            let body: serde_json::Value = r.json().await.unwrap();
            (status, body)
        }
    };
    for i in 0..3 {
        let private = attest(i, app.clone()).await;
        let unknown = attest(i, "no-such-app".to_owned()).await;
        assert_eq!(private.0, 404, "node {i}: {private:?}");
        assert_eq!(private, unknown, "node {i}: a private app reads as no app");
    }
}

/// `GET /attestation?appHash=` bound whatever hash the caller named into the quote, so a
/// quote could say a node runs a bundle it never held. It now binds only the bundle of an app
/// placed on the node, and refuses any other hash.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn attestation_binds_only_a_bundle_the_node_runs() {
    let c = ProxiedCluster::start().await;
    let leader = c.system_leader();
    let (alice, _a) = signed_up(&c, leader, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let created = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(wire)
        .unwrap();
    let replicas: Vec<u64> = alice
        .apps()
        .get(created["appId"].as_str().unwrap())
        .await
        .map(wire)
        .unwrap()["replicas"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_u64)
        .collect();
    let plain = reqwest::Client::new();
    let status = |i: usize, hash: String| {
        let url = format!(
            "{}attestation?nonce={}&appHash={hash}",
            c.direct[i],
            hex::encode([7_u8; 32])
        );
        let plain = plain.clone();
        async move { plain.get(url).send().await.unwrap().status().as_u16() }
    };
    let i = usize::try_from(replicas[0] - 1).unwrap();
    assert_eq!(status(i, bundle.clone()).await, 200, "the bundle it runs");
    assert_eq!(
        status(i, hex::encode([9_u8; 32])).await,
        404,
        "a hash it never held"
    );
}

/// A deployment deleted through the system leader is gone for an anonymous
/// reader on a follower that has not applied the delete yet: the public read
/// must not serve the copy that follower still holds (the intermittent
/// `deployments::accounts_and_organizations_own_deployments_their_managers_change`
/// failure).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_deployment_deleted_through_the_leader_is_gone_on_a_follower_behind() {
    let c = ProxiedCluster::start().await;
    let leader = c.system_leader();
    let follower = (0..3).find(|i| *i != leader).unwrap();
    let (alice, mut alice_pk) = signed_up(&c, leader, "alice").await;
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let created = alice
        .deployments()
        .create(
            "labs",
            typed(json!({ "account": alice_id })),
            Some(&mut alice_pk),
        )
        .await
        .map(wire)
        .unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    let follower_node = &c.nodes[follower].node;
    let here = || follower_node.sys(|s| s.deployments.records.contains_key(&id));
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the follower holds the deployment",
        &here,
    )
    .await;
    let anonymous = c.client(follower);
    let shown = anonymous.deployments().get(&id).await.map(wire);
    assert!(shown.is_ok(), "{:?}", shown.err());

    // Hold the follower, delete through the leader, then read anonymously
    // on the follower.
    c.hold[follower].send_replace(true);
    let _deleted = alice
        .deployments()
        .delete(&id, Some(&mut alice_pk))
        .await
        .unwrap();
    assert!(here(), "the follower must still hold the deployment");
    let read = tokio::spawn({
        let id = id.clone();
        async move { anonymous.deployments().get(&id).await.map(wire) }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    c.hold[follower].send_replace(false);
    let err = read
        .await
        .unwrap()
        .expect_err("a deployment deleted before the request must be gone");
    assert_eq!(err.code(), Some("NOT_FOUND"), "{err}");
}

/// Read-index rounds every node began on the system group so far
/// (`calimero_system_read_rounds_total`).
fn rounds(c: &ProxiedCluster) -> u64 {
    c.nodes
        .iter()
        .map(|r| r.node.sys_rounds.load(std::sync::atomic::Ordering::SeqCst))
        .sum()
}

/// A client's call costs one read-index round on the system group, whichever
/// node it enters and wherever the app's leader is: the round the gate makes
/// for the request covers the checks the app's leader makes before it runs
/// the call (`Node::sys_fresh_from`). Before, the leader ran a round of its
/// own (two per call, three when the call entered a follower replica first);
/// a strong view was one, and stays one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_call_costs_one_system_read_round() {
    let c = ProxiedCluster::start().await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let _warm = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "0" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    for entry in 0..3 {
        // Alice's session on the node the requests enter.
        let client = c.client(entry);
        let _s = client.sign_in(&mut pk).await.unwrap();
        for n in 0..3 {
            let before = rounds(&c);
            let _r = client
                .apps()
                .call(
                    &app,
                    "set",
                    Some(json!({ "key": "k", "value": n.to_string() })),
                    None,
                    None,
                    None,
                )
                .await
                .unwrap();
            let call = rounds(&c) - before;
            let before = rounds(&c);
            let _v = client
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
            let view = rounds(&c) - before;
            assert_eq!(
                (call, view),
                (1, 1),
                "system read rounds of one call and one strong view entering node {entry}"
            );
        }
    }
}

/// A revocation committed before a call's round holds on the app's leader,
/// though the leader has not applied it when the call reaches it, and no node
/// runs a round for the call there: the call carries the index its gate's
/// round named (`CallRequest::sys_index`) and the leader waits to apply it
/// (`Node::sys_fresh_from`). Without that wait the leader would run the call
/// on its stale grant and commit it.
///
/// Apps get two replicas, so a later app is led by a node other than the
/// system leader (placement takes the least loaded, then the lowest id); its
/// leader's peer traffic, the system appends included, is held. The call is
/// handed to the leader as `internal/call` hands it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_revocation_committed_before_the_round_holds_on_a_leader_behind() {
    let c = ProxiedCluster::start_with(|cfg| cfg.replicas = 2).await;
    let sys_leader = c.system_leader();
    let (alice, mut a) = signed_up(&c, sys_leader, "alice").await;
    let (bob, _b) = signed_up(&c, sys_leader, "bob").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let org = shared_org(&alice, &mut a, &bob).await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let mut placed = None;
    for n in 0..4 {
        let app = alice
            .apps()
            .create(typed(
                json!({ "name": &format!("kv{n}"), "bundle": &bundle, "org": &org }),
            ))
            .await
            .map(|a| a.app_id)
            .unwrap();
        let leader = crate::harness::poll::found(
            crate::harness::poll::EVENTUALLY,
            "the app has a leader",
            || {
                (0..3).find(|i| {
                    c.nodes[*i]
                        .node
                        .hosted(&app)
                        .is_some_and(|g| g.status().is_leader)
                })
            },
        )
        .await;
        if leader != sys_leader {
            placed = Some((app, leader));
            break;
        }
    }
    let (app, app_leader) = placed.expect("an app led by a node other than the system leader");
    let _ok = alice
        .apps()
        .access(
            &app,
            vec![typed(json!({ "kind": "account", "account": bob_id }))],
        )
        .await
        .unwrap();
    let leader_node = std::sync::Arc::clone(&c.nodes[app_leader].node);
    let reaches = || {
        leader_node.sys(|s| {
            s.apps
                .records
                .get(&app)
                .is_some_and(|a| s.may_reach_self(a, Some(&bob_id)))
        })
    };
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the app's leader must hold the grant",
        &reaches,
    )
    .await;
    let bob_call = |value: &str| {
        CallRequest::new(
            app.clone(),
            "set".into(),
            json!({ "key": "k", "value": value }),
            Caller::Account {
                account: bob_id.clone(),
            },
        )
    };
    let granted = leader_node.call_component(&bob_call("0")).await.unwrap();
    assert!(granted.error.is_null(), "granted: {:?}", granted.error);

    // Hold the app's leader, revoke Bob through the system leader, then make
    // the round a request would make now.
    c.hold[app_leader].send_replace(true);
    let _ok = alice.apps().access(&app, vec![]).await.unwrap();
    let (index, _caught_up) = c.nodes[sys_leader].node.sys_fresh_index().await;
    let index = index.expect("the system leader names its index");
    assert!(
        reaches(),
        "the app's leader must not have applied the revocation"
    );

    let before = rounds(&c);
    let call = tokio::spawn({
        let node = std::sync::Arc::clone(&leader_node);
        let req = CallRequest {
            sys_index: Some(index),
            ..bob_call("1")
        };
        async move { node.call_component(&req).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    c.hold[app_leader].send_replace(false);
    let answer = call.await.unwrap().expect("an answer");
    assert_eq!(
        answer.error.as_str(),
        Some(NOT_REACHED),
        "a revocation committed before the round must hold: {:?}",
        answer.result
    );
    assert_eq!(rounds(&c), before, "the call must run no round of its own");
}

/// A signed single-service `.mpk` of `com.test.undo` at `version` running `wasm`.
fn undo_release(version: &str, wasm: &[u8]) -> Vec<u8> {
    let key = ed25519_dalek::SigningKey::from_bytes(&[46; 32]);
    let sha = |b: &[u8]| hex::encode(calimero_identity::sha256(b));
    let manifest = calimero_bundle::BundleManifest {
        version: "1.0".to_owned(),
        package: "com.test.undo".to_owned(),
        app_version: version.to_owned(),
        signer_id: Some(calimero_bundle::derive_signer_id_did_key(
            key.verifying_key().as_bytes(),
        )),
        min_runtime_version: "0.1.0".to_owned(),
        metadata: None,
        handlers: None,
        build_info: None,
        interfaces: None,
        wasm: Some(calimero_bundle::BundleArtifact {
            path: "app.wasm".to_owned(),
            hash: sha(wasm),
            size: wasm.len() as u64,
        }),
        abi: None,
        compute: None,
        links: None,
        frontend: None,
        frontend_aliases: Vec::new(),
        outbound: Vec::new(),
        secrets: None,
        uses: None,
        upgrades: None,
        instance_org: None,
        guests: None,
        lineage: None,
        services: None,
        files: None,
        bytes: None,
        recipes: Vec::new(),
        signature: None,
    };
    let mut manifest = serde_json::to_value(&manifest).unwrap();
    calimero_bundle::sign_manifest_json(&mut manifest, &key).unwrap();
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    for (name, bytes) in [
        ("manifest.json", serde_json::to_vec(&manifest).unwrap()),
        ("app.wasm", wasm.to_vec()),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_path(name).unwrap();
        header.set_size(bytes.len() as u64);
        header.set_cksum();
        tar.append(&header, bytes.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

/// The node that took an upgrade's
/// restore point may still host the app and be behind its group. What an undo would lose
/// is then read from a majority of the app's replicas, the furthest counting, as where
/// that node no longer hosts it, never from its own applied index alone: a write it has
/// not applied yet is still a write the undo takes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_counts_lost_writes_from_a_majority_where_the_restore_points_node_lags() {
    let c = ProxiedCluster::start().await;
    let (alice, mut pk) = signed_up(&c, c.system_leader(), "alice").await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    // The second release runs the same module under another custom section.
    let mut v11 = kv_wasm();
    v11.extend_from_slice(&[0, 4, 3, b'v', b'1', b'1']);
    for (version, wasm) in [("1.0.0", kv_wasm()), ("1.1.0", v11)] {
        let _ = alice
            .packages()
            .upload(undo_release(version, &wasm), None)
            .await
            .unwrap();
    }
    let app = alice
        .apps()
        .create(typed(json!({
            "name": "notes", "package": "com.test.undo", "version": "1.0.0", "org": org,
        })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let leader = crate::harness::poll::found(
        crate::harness::poll::EVENTUALLY,
        "the app's group elects a leader",
        || {
            (0..3).find(|i| {
                c.nodes[*i]
                    .node
                    .hosted(&app)
                    .is_some_and(|g| g.status().is_leader)
            })
        },
    )
    .await;
    let holder = (0..3).find(|i| *i != leader).unwrap();

    // Upgraded through a follower, which takes the restore point itself.
    let at_holder = c.client(holder);
    let _s = at_holder.sign_in(&mut pk).await.unwrap();
    let at_leader = c.client(leader);
    let _s = at_leader.sign_in(&mut pk).await.unwrap();
    let _up = at_holder
        .apps()
        .upgrade(&app, typed(json!({ "version": "1.1.0" })), Some(&mut pk))
        .await
        .unwrap();
    let holder_node = &c.nodes[holder].node;
    let point = crate::harness::poll::found(
        crate::harness::poll::EVENTUALLY,
        "the upgrade logged a restore point",
        || {
            holder_node.sys(|s| {
                s.apps
                    .records
                    .get(&app)
                    .and_then(|a| a.restore_point.clone())
                    .and_then(|p| p.file)
            })
        },
    )
    .await;
    assert_eq!(point.node, holder as u64 + 1, "taken on the holder");
    // The holder applied the upgrade, and the system log has settled, before it is held.
    let holder_group = holder_node.hosted(&app).unwrap();
    let leader_group = c.nodes[leader].node.hosted(&app).unwrap();
    for _ in 0..200 {
        let leaders = leader_group.read_local(|m, _| m.state.last_index);
        if holder_group.read_local(|m, _| m.state.last_index) == leaders {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;

    // Held, the holder misses a write the other two commit.
    c.hold[holder].send_replace(true);
    let _r = at_leader
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "after" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(
        holder_group.read_local(|m, _| m.last_write_ms()).is_none(),
        "the holder must not have applied the write"
    );

    let plan = at_holder
        .transport()
        .json(calimero_client::Request::new(
            reqwest::Method::GET,
            format!("apps/{app}/undo").as_str(),
        ))
        .await;
    c.hold[holder].send_replace(false);
    let plan: serde_json::Value = plan.unwrap();
    assert_eq!(plan["available"], true, "{plan}");
    let lost = &plan["apps"][0]["lostWrites"];
    assert_eq!(
        lost["any"], true,
        "the write the holder has not applied is lost all the same: {plan}"
    );
    assert!(
        lost["entriesSince"].as_u64().is_some_and(|n| n >= 2),
        "the upgrade and the write since the restore point: {plan}"
    );
}

/// With a non-zero `sys_read_lease`, authenticated requests arriving within the
/// lease share one system read-index round instead of each running its own —
/// and the reuse is of the read index only, never of the credential check, so a
/// forged session is still refused within the same window.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_read_index_lease_reuses_a_round_without_skipping_the_credential() {
    let entry = 1;
    let c = ProxiedCluster::start_with(|cfg| {
        cfg.sys_read_lease = Duration::from_millis(500);
    })
    .await;
    let (alice, _pk) = signed_up(&c, entry, "alice").await;

    // One authenticated read confirms a fresh index and caches it; ten more in
    // quick succession, well within the lease, reuse it rather than running a
    // round each.
    alice.auth().me().await.unwrap();
    let before = rounds(&c);
    for _ in 0..10 {
        alice
            .auth()
            .me()
            .await
            .expect("a valid session authenticates");
    }
    let reused = rounds(&c) - before;
    assert!(
        reused <= 2,
        "the lease did not reuse the round: {reused} rounds for 10 reads"
    );

    // A forged session presented within that same lease is still refused: the
    // lease reuses the read index, it does not skip judging the credential.
    let forged = calimero_identity::mint_session(
        &[7; 32],
        &calimero_identity::SessionClaims {
            account: "alice".into(),
            session: "s1".into(),
            expires_at: u64::MAX,
            passkey: None,
            app: None,
            origin: None,
            registration: String::new(),
            node: c.nodes[entry].node.config.node_id,
            key: calimero_identity::b64url(&c.nodes[entry].node.receipt_public()),
        },
    );
    let forger = c.client(entry);
    forger.use_api_key(&forged).await;
    let e = forger
        .auth()
        .me()
        .await
        .expect_err("a forged session is refused");
    assert_eq!(e.code(), Some("UNAUTHENTICATED"), "{e}");
}

/// Under `ELECTION_MIN_MS`, past which a node refuses the lease; `Leased::prime` keeps it from
/// lapsing, so no test races it.
const LEASE: Duration = Duration::from_secs(1);

/// Bob, a member of Alice's organization, and his API key, both using the organization's app
/// through a follower whose access checks may reuse a round for [`LEASE`].
struct Leased {
    c: ProxiedCluster,
    follower: usize,
    alice: Client,
    alice_pk: SoftAuthenticator,
    /// Bob on the leader, where he revokes his key.
    bob_at_leader: Client,
    bob_pk: SoftAuthenticator,
    bob: Client,
    machine: Client,
    bob_id: String,
    key_id: String,
    org: String,
    app: String,
}

impl Leased {
    async fn start() -> Self {
        let c = ProxiedCluster::start_with(|cfg| {
            cfg.sys_read_lease = LEASE;
            // A check on the held follower waits for the release, never goes ahead without it.
            cfg.read_wait = Duration::from_secs(20);
        })
        .await;
        let leader = c.system_leader();
        let (alice, mut alice_pk) = signed_up(&c, leader, "alice").await;
        let (bob_at_leader, mut bob_pk) = signed_up(&c, leader, "bob").await;
        let bob_id = bob_at_leader.auth().me().await.unwrap().account_id;
        let org = shared_org(&alice, &mut alice_pk, &bob_at_leader).await;
        let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
        let app = alice
            .apps()
            .create(typed(
                json!({ "name": "kv", "bundle": bundle, "org": org, "grants": [{ "kind": "org" }] }),
            ))
            .await
            .unwrap()
            .app_id;
        let made = bob_at_leader
            .auth()
            .apikey_create(typed(json!({ "label": "ci" })), Some(&mut bob_pk))
            .await
            .unwrap();
        let follower = c.follower_of(&org).await;
        let bob = c.client(follower);
        let _s = bob.sign_in(&mut bob_pk).await.unwrap();
        let machine = c.client(follower);
        machine.use_api_key(&made.key).await;
        Self {
            c,
            follower,
            alice,
            alice_pk,
            bob_at_leader,
            bob_pk,
            bob,
            machine,
            bob_id,
            key_id: made.key_id,
            org,
            app,
        }
    }

    fn follower(&self) -> &calimero_node::Node {
        &self.c.nodes[self.follower].node
    }

    /// Whether the follower's own state still holds Bob's membership and his key.
    fn follower_holds(&self) -> (bool, bool) {
        let node = self.follower();
        let member = node
            .org_of(&self.org)
            .is_some_and(|o| o.members.contains_key(self.bob_id.as_str()));
        let key = node.sys(|s| {
            s.accounts
                .api_keys
                .values()
                .any(|k| k.key_id == self.key_id)
        });
        (member, key)
    }

    /// Bob and his key are let in by rounds the follower may reuse until its leases are let go
    /// (`Node::keep_read_leases`).
    async fn prime(&self) {
        assert!(self.follower().sys_caught_up().await);
        let _p = self.bob.apps().presence_get(&self.app).await.unwrap();
        let _me = self.machine.auth().me().await.unwrap();
        self.follower().keep_read_leases(true);
    }

    /// Bob is removed from the organization, and his key revoked, through the leader.
    async fn cut_off(&mut self) {
        let _ok = self
            .alice
            .orgs()
            .remove_member(&self.org, &self.bob_id, Some(&mut self.alice_pk))
            .await
            .unwrap();
        let _ok = self
            .bob_at_leader
            .auth()
            .apikey_revoke(&self.key_id, Some(&mut self.bob_pk))
            .await
            .unwrap();
    }
}

/// The lease is the most a removal lags: on a follower that has not applied it, a removed
/// member and a revoked API key may be let in on the round confirmed before, and once the
/// lease has passed the next request waits for the removal and is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removal_lags_no_longer_than_the_lease_on_a_follower_behind() {
    let mut l = Leased::start().await;
    let dir = l.follower().config.data_dir.clone();
    let tenant = l.follower().sys(|s| s.tenant_groups[&l.org]);
    let groups = [calimero_node::node::SYSTEM_GROUP, tenant];
    l.prime().await;
    for g in groups {
        calimero_log::testing::hold_apply(&dir, g);
    }
    l.cut_off().await;
    assert_eq!(l.follower_holds(), (true, true), "the follower is behind");

    let member = l.bob.apps().presence_get(&l.app).await;
    let key = l.machine.auth().me().await;
    assert!(member.is_ok(), "within the lease: {member:?}");
    assert!(key.is_ok(), "within the lease: {key:?}");

    // Any round from before the removals is past its lease by then.
    l.follower().keep_read_leases(false);
    tokio::time::sleep(LEASE).await;
    let rounds = || {
        l.follower()
            .sys_rounds
            .load(std::sync::atomic::Ordering::SeqCst)
    };
    let before = rounds();
    let release = async {
        crate::harness::poll::until(
            crate::harness::poll::EVENTUALLY,
            "a check past the lease runs a round of its own",
            || rounds() > before,
        )
        .await;
        for g in groups {
            calimero_log::testing::release_apply(&dir, g);
        }
    };
    let presence = l.bob.apps();
    let me = l.machine.auth();
    let (member, key, ()) = tokio::join!(presence.presence_get(&l.app), me.me(), release);
    let e = member.expect_err("a removed member is refused once the lease has passed");
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
    let e = key.expect_err("a revoked key is refused once the lease has passed");
    assert_eq!(e.code(), Some("UNAUTHENTICATED"), "{e}");
}

/// The lease reuses an index, never an answer: a replica that applied the removal refuses at
/// once, while the round that let the member and the key in is still leased.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_up_to_date_replica_refuses_a_removed_member_within_the_lease() {
    let mut l = Leased::start().await;
    l.prime().await;
    l.cut_off().await;
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the follower applies the removals",
        || l.follower_holds() == (false, false),
    )
    .await;
    let member = l.bob.apps().presence_get(&l.app).await;
    let key = l.machine.auth().me().await;
    let e = member.expect_err("a removed member is refused at once");
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
    let e = key.expect_err("a revoked key is refused at once");
    assert_eq!(e.code(), Some("UNAUTHENTICATED"), "{e}");
}

/// A credential that cannot be valid is refused before the request costs a
/// read-index round on the system group, and is not held open: junk, a
/// malformed API key, a visitor credential whose signature does not hold and a
/// session token its issuer did not sign cost no round. A well-formed API key
/// no account has costs at most one round and answers at once rather than
/// waiting out `Config::read_wait` for it to appear; the same key again costs
/// none (`UNKNOWN_API_KEYS`).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_credential_that_cannot_be_valid_costs_no_system_read_round() {
    let c = ProxiedCluster::start().await;
    let entry = 1;
    let client = c.client(entry);
    // The sealed session first, so the requests below carry only the credential.
    let _anonymous = client.auth().me().await;
    let forged_session = calimero_identity::mint_session(
        &[7; 32],
        &calimero_identity::SessionClaims {
            account: "alice".into(),
            session: "s1".into(),
            expires_at: u64::MAX,
            passkey: None,
            app: None,
            origin: None,
            registration: String::new(),
            node: c.nodes[entry].node.config.node_id,
            key: calimero_identity::b64url(&c.nodes[entry].node.receipt_public()),
        },
    );
    let malformed_key = format!("cal_{}", "!".repeat(43));
    let (unknown_key, _hash) = calimero_identity::new_api_key();
    // Each credential, by name, and the most read-index rounds it may cost.
    let cases = [
        ("junk", "junk", 0),
        ("short API key", "cal_short", 0),
        ("API key of other characters", malformed_key.as_str(), 0),
        ("unsigned visitor", "vis1.token.key.1.signature", 0),
        ("forged session", forged_session.as_str(), 0),
        ("unknown API key", unknown_key.as_str(), 1),
        ("the same unknown API key again", unknown_key.as_str(), 0),
    ];
    let mut costs = Vec::new();
    for (name, bogus, _) in &cases {
        client.use_api_key(bogus).await;
        let before = rounds(&c);
        let started = std::time::Instant::now();
        let e = client.auth().me().await.expect_err(name);
        let took = started.elapsed();
        assert_eq!(e.code(), Some("UNAUTHENTICATED"), "{name}: {e}");
        costs.push((rounds(&c) - before, took));
    }
    let table: Vec<String> = cases
        .iter()
        .zip(&costs)
        .map(|((name, _, _), (n, took))| format!("{name}: {n} rounds, {} ms", took.as_millis()))
        .collect();
    eprintln!("{}", table.join("\n"));
    for ((name, _, most), (n, took)) in cases.iter().zip(&costs) {
        assert!(
            n <= most,
            "{name} cost {n} system read rounds:\n{}",
            table.join("\n")
        );
        // Under `Config::read_wait` (2 s): nothing waits for the key to appear.
        assert!(
            *took < Duration::from_millis(1500),
            "{name} was held open {took:?}:\n{}",
            table.join("\n")
        );
    }
}

/// Under a read-index lease (`Config::sys_read_lease`), a grant committed
/// through the leader is honoured at once by a follower whose leased index
/// predates it: the follower ran a round a moment before, and a refusal judged
/// on that leased index is judged again on a round of its own. Without that,
/// the lease would refuse a just-granted account until it lapsed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn under_a_lease_a_grant_committed_elsewhere_is_honoured_at_once() {
    let c = ProxiedCluster::start_with(|cfg| {
        cfg.sys_read_lease = Duration::from_millis(500);
    })
    .await;
    let leader = c.system_leader();
    let (alice, mut a) = signed_up(&c, leader, "alice").await;
    let (bob, mut b) = signed_up(&c, leader, "bob").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let org = shared_org(&alice, &mut a, &bob).await;
    let follower = c.follower_of(&org).await;
    let bob = c.client(follower);
    let _s = bob.sign_in(&mut b).await.unwrap();
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let created = alice
        .apps()
        .create(typed(json!({
            "name": "kv", "bundle": bundle, "org": org, "grants": [],
        })))
        .await
        .map(wire)
        .unwrap();
    let app = created["appId"].as_str().unwrap().to_owned();
    let follower_node = &c.nodes[follower].node;
    let _record = follower_node.app(&app).await.unwrap();

    // Hold the leader's appends to the follower; Bob's view of the app through
    // it now, refused before the grant, confirms root's and the organization's
    // rounds, which the lease lets the next checks reuse.
    c.hold[follower].send_replace(true);
    let refused = bob
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "k" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .expect_err("Bob has no grant yet");
    assert!(refused.to_string().starts_with("404"), "{refused}");
    let _ok = alice
        .apps()
        .access(
            &app,
            vec![typed(json!({ "kind": "account", "account": bob_id }))],
        )
        .await
        .unwrap();

    let call = tokio::spawn({
        let app = app.clone();
        async move {
            bob.apps()
                .view(
                    &app,
                    "get",
                    Some(json!({ "key": "k" })),
                    Some(ViewsRequestConsistency::Strong),
                    None,
                )
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    c.hold[follower].send_replace(false);
    let read = call.await.unwrap();
    assert!(
        read.is_ok(),
        "a grant committed within the lease must be honoured: {:?}",
        read.err()
    );
}

/// Under a read-index lease, `GET /apps/{app}` honours a grant committed through the leader
/// at once on a follower whose leased state predates it, as `gate` does: a refusal is
/// judged again on rounds of its own ([`Node::leased`]). Without that it answered `404`
/// until the lease lapsed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn under_a_lease_an_app_granted_elsewhere_is_readable_at_once() {
    let c = ProxiedCluster::start_with(|cfg| {
        cfg.sys_read_lease = Duration::from_millis(500);
    })
    .await;
    let leader = c.system_leader();
    let (alice, mut a) = signed_up(&c, leader, "alice").await;
    let (bob, mut b) = signed_up(&c, leader, "bob").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let org = shared_org(&alice, &mut a, &bob).await;
    let follower = c.follower_of(&org).await;
    let bob = c.client(follower);
    let _s = bob.sign_in(&mut b).await.unwrap();
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let created = alice
        .apps()
        .create(typed(json!({
            "name": "kv", "bundle": bundle, "org": org, "grants": [],
        })))
        .await
        .map(wire)
        .unwrap();
    let app = created["appId"].as_str().unwrap().to_owned();
    let follower_node = &c.nodes[follower].node;
    let _record = follower_node.app(&app).await.unwrap();

    // Hold the leader's appends to the follower; Bob's view of the app through
    // it now, refused before the grant, confirms root's and the organization's
    // rounds, which the lease lets the next checks reuse.
    c.hold[follower].send_replace(true);
    let refused = bob
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "k" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .expect_err("Bob has no grant yet");
    assert!(refused.to_string().starts_with("404"), "{refused}");
    let _ok = alice
        .apps()
        .access(
            &app,
            vec![typed(json!({ "kind": "account", "account": bob_id }))],
        )
        .await
        .unwrap();

    let call = tokio::spawn({
        let app = app.clone();
        async move { bob.apps().get(&app).await }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    c.hold[follower].send_replace(false);
    let read = call.await.unwrap();
    assert!(
        read.is_ok(),
        "an app granted within the lease must be readable: {:?}",
        read.err()
    );
}

/// Under a read-index lease, a fresh read made outside an access check takes a round of its
/// own every time: code that looks again after a refresh (a passkey's origin, an
/// organization made a moment ago, a session to revoke) never reads a leased state.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn under_a_lease_a_fresh_read_outside_an_access_check_takes_its_own_round() {
    let c = ProxiedCluster::start_with(|cfg| {
        cfg.sys_read_lease = Duration::from_millis(500);
    })
    .await;
    let node = &c.nodes[1].node;
    assert!(node.sys_fresh().await);
    let before = node.sys_rounds.load(std::sync::atomic::Ordering::Relaxed);
    for _ in 0..3 {
        assert!(node.sys_fresh().await);
    }
    let after = node.sys_rounds.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        after - before,
        3,
        "a fresh read outside a check reused a leased round"
    );
}

/// Under a read-index lease, an API key made through the leader is accepted at
/// once on a follower whose leased index predates it, and is never remembered
/// as unknown: a missing key is looked for again after a round of its own.
/// Without that, the key was refused and then refused for `UNKNOWN_API_KEY_TTL`
/// (60 s) on that node, far past the lease.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn under_a_lease_a_key_made_elsewhere_is_accepted_at_once() {
    let c = ProxiedCluster::start_with(|cfg| {
        cfg.sys_read_lease = Duration::from_millis(500);
    })
    .await;
    let leader = c.system_leader();
    let follower = (0..3).find(|i| *i != leader).unwrap();
    let (alice, mut pk) = signed_up(&c, leader, "alice").await;
    let warm = c.client(follower);
    let _s = warm.sign_in(&mut pk).await.unwrap();

    c.hold[follower].send_replace(true);
    warm.auth().me().await.unwrap();
    let key = alice
        .auth()
        .apikey_create(typed(json!({ "label": "ci" })), Some(&mut pk))
        .await
        .map(|k| k.key)
        .unwrap();
    let keyed = c.client(follower);
    keyed.use_api_key(&key).await;
    let me = tokio::spawn(async move {
        let first = keyed.auth().me().await.map(|_| ());
        let again = keyed.auth().me().await.map(|_| ());
        (first, again)
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    c.hold[follower].send_replace(false);
    let (first, again) = me.await.unwrap();
    assert!(
        first.is_ok(),
        "a key made within the lease must be accepted: {:?}",
        first.err()
    );
    assert!(
        again.is_ok(),
        "and not remembered as unknown: {:?}",
        again.err()
    );
}
