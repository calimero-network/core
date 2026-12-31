//! The inbound gate ([Between nodes](https://calimero-network.github.io/core/protocol/networking/#between-nodes)):
//! what a node on a release an owner has not approved must not be able to do,
//! tried the way such a node would: with the cluster secret, over its own
//! sealed channel, by proposing system commands, by minting sessions.
//!
//! - The internal routes judge which node calls and its release.
//! - A decision carries its maker's proof, checked where it applies.
//! - A Raft message's sender is the node that sent it, a group member.
//! - Sessions are signed by the node that issued them, not by a key every
//!   node holds.
//!
//! Builds the component kv fixture `apps/fixture-kv` from this checkout
//! (see `harness/cluster.rs`).

use std::sync::Arc;
use std::time::Duration;

use calimero_client::attest::HttpAttestor;
use calimero_client::types::ViewsRequestConsistency;
use calimero_client::{Client, Policy, Request};
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::node::{ViewRequest, REFUSAL_ROUND_EVERY, SYSTEM_GROUP};
use calimero_node::types::Caller;
use calimero_node::Running;
use calimero_sealed::client::SealedTransport as SealedClient;
use serde_json::{json, Value};

use crate::{common, harness};

use harness::{kv_wasm, signed_up, typed, wire, Cluster};
use reqwest::Method;

fn running(c: &Cluster, i: usize) -> &Running {
    c.nodes[i].as_ref().unwrap()
}

fn mock_policy() -> Policy {
    Policy {
        allow_mock: true,
        ..Policy::default()
    }
}

/// A sealed channel to node `to` opened as node `from` would open it: Noise IK
/// with `from`'s own transport key. What a node's image can do whatever its
/// code: it holds its key and the cluster secret.
pub(crate) fn as_node(c: &Cluster, from: usize, to: usize) -> SealedClient {
    SealedClient::identified_as(
        c.urls[to].parse().unwrap(),
        reqwest::Client::new(),
        Arc::new(HttpAttestor {
            policy: mock_policy(),
            seen_release: Arc::default(),
        }),
        running(c, from).node.transport.static_key(),
        running(c, from).node.sealed_peer_proof(),
    )
}

/// An anonymous sealed channel to node `to` (Noise NK): what nodes from
/// before identified sessions open.
fn anonymous(c: &Cluster, to: usize) -> SealedClient {
    SealedClient::attested(
        c.urls[to].parse().unwrap(),
        reqwest::Client::new(),
        Arc::new(HttpAttestor {
            policy: mock_policy(),
            seen_release: Arc::default(),
        }),
    )
}

/// Send a peer request with the cluster secret, naming node `claimed`.
async fn peer_send(
    c: &Cluster,
    channel: &SealedClient,
    to: usize,
    get: bool,
    path: &str,
    body: &Value,
    claimed: u64,
) -> (u16, Value) {
    let url = format!("{}{path}", c.urls[to]);
    let http = reqwest::Client::new();
    let builder = if get {
        http.get(url)
    } else {
        http.post(url).json(body)
    };
    let req = builder
        .header("x-cluster-auth", running(c, 0).node.cluster_secret())
        .header("x-calimero-node", claimed.to_string())
        .build()
        .unwrap();
    let resp = channel.execute(req).await.unwrap();
    let status = resp.status().as_u16();
    let v = if get {
        Value::Null
    } else {
        resp.json().await.unwrap_or(Value::Null)
    };
    (status, v)
}

/// Node 3 runs a release (2.0.0) nobody approved; nodes 1 and 2 run 1.0.0,
/// which accounts that sign up on them approve.
async fn split_cluster() -> Cluster {
    Cluster::start_with(3, |cfg| {
        cfg.tee_release = Some(if cfg.node_id == 3 { "2.0.0" } else { "1.0.0" }.into());
    })
    .await
}

/// Alice's kv app on nodes 1 and 2, holding `k = v1`.
async fn alices_app(c: &Cluster) -> (Client, SoftAuthenticator, String, String, String) {
    let (alice, key) = signed_up(c, 0, "alice").await;
    let account = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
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
    let mut replicas: Vec<u64> = serde_json::from_value(created["replicas"].clone()).unwrap();
    replicas.sort_unstable();
    assert_eq!(
        replicas,
        vec![1, 2],
        "the unapproved node is placed nothing"
    );
    let _ = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "v1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    (alice, key, account, app, bundle)
}

// -------------------------------------------- internal routes and Raft senders

/// A node on an unapproved release holds the cluster secret and opens sealed
/// channels like any node, so the cluster secret alone must not open
/// `/internal/view`, `call`, `events`, `storage`, `blob/held`, `app-ready`,
/// `blob/get` or `raft` to it: each judges the caller: its key, the node
/// whose address attests that key, and that node's release.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_on_an_unapproved_release_reaches_no_app_through_internal_routes() {
    let c = split_cluster().await;
    let (alice, _key, account, app, _bundle) = alices_app(&c).await;
    let caller = Caller::Account {
        account: account.clone(),
    };
    let view = serde_json::to_value(ViewRequest {
        strong: false,
        ..ViewRequest::new(
            app.clone(),
            "get".into(),
            json!({ "key": "k" }),
            caller.clone(),
        )
    })
    .unwrap();
    let call = json!({
        "appId": app, "method": "set", "args": { "key": "k", "value": "x" },
        "caller": serde_json::to_value(&caller).unwrap(),
    });
    let group = running(&c, 0).node.sys(|s| s.apps.records[&app].group);

    // Node 2 runs an approved release: it is answered.
    let approved = as_node(&c, 1, 0);
    let (status, v) = peer_send(&c, &approved, 0, false, "internal/view", &view, 2).await;
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["result"], json!("v1"));

    // Node 3 is refused on every route that reaches the app's data.
    let node3 = as_node(&c, 2, 0);
    let routes: Vec<(String, bool, Value)> = vec![
        ("internal/view".into(), false, view.clone()),
        ("internal/call".into(), false, call.clone()),
        ("internal/storage".into(), false, json!({ "app": app })),
        ("internal/last-write".into(), false, json!({ "app": app })),
        ("internal/xcalls".into(), false, json!({ "app": app })),
        (
            "internal/restore-point".into(),
            false,
            json!({ "app": app, "op": "secrets", "group": group }),
        ),
        (
            "internal/restore-point".into(),
            false,
            json!({ "app": app, "op": "holdSecrets", "request": "r", "source": "s" }),
        ),
        (
            "internal/restore-point".into(),
            false,
            json!({ "app": app, "op": "forgetSecrets", "request": "r" }),
        ),
        (
            "internal/blob/held".into(),
            false,
            json!({ "app": app, "id": hex::encode([7; 32]) }),
        ),
        (
            "internal/blob/held".into(),
            false,
            json!({ "app": "no-such-app", "id": hex::encode([7; 32]) }),
        ),
        ("internal/app-ready".into(), false, json!({ "appId": app })),
        (
            "internal/await-leader".into(),
            false,
            json!({ "app": app, "group": group }),
        ),
        (
            "internal/blob/get".into(),
            false,
            json!({ "hash": hex::encode([7; 32]) }),
        ),
        (
            format!("internal/events?app={app}&from=0"),
            true,
            Value::Null,
        ),
    ];
    for (path, get, body) in &routes {
        let (status, v) = peer_send(&c, &node3, 0, *get, path, body, 3).await;
        assert_eq!(status, 403, "{path}: {v}");
    }
    // Claiming to be node 2 does not help: node 2's address attests another key.
    let (status, v) = peer_send(&c, &node3, 0, false, "internal/view", &view, 2).await;
    assert_eq!(status, 403, "{v}");

    // A Raft append for the app's group, from node 3, is refused, whether
    // it names node 3 or node 1 (the app's leader) as its sender.
    for sender in [3, 1] {
        let rpc = json!({
            "group": group,
            "rpc": { "Vote": {
                "vote": { "leader_id": { "term": 1_000, "node_id": sender }, "committed": false },
                "last_log_id": null,
            } },
        });
        let (status, v) = peer_send(&c, &node3, 0, false, "internal/raft", &rpc, 3).await;
        assert_eq!(status, 403, "sender {sender}: {v}");
    }
    // Nor in a batch of heartbeats: the batch is taken, the app group's
    // item is answered with the same refusal and reaches no group.
    let batch = json!({
        "target": 1,
        "items": [{ "group": group, "rpc": { "Append": {
            "vote": { "leader_id": { "term": 1_000, "node_id": 3 }, "committed": true },
            "prev_log_id": null, "leader_commit": null, "entries": [],
        } } }],
    });
    let (status, v) = peer_send(&c, &node3, 0, false, "internal/raft-batch", &batch, 3).await;
    assert_eq!(status, 200, "{v}");
    let refused = v[0]["Error"].as_str().unwrap_or_default();
    assert!(refused.contains("FORBIDDEN"), "{v}");
    // The system group still takes node 3's messages: it is a registered node
    // (decision 7: any release may be a system voter).
    let rpc = json!({
        "group": SYSTEM_GROUP,
        "rpc": { "Vote": {
            "vote": { "leader_id": { "term": 0, "node_id": 3 }, "committed": false },
            "last_log_id": null,
        } },
    });
    let (status, v) = peer_send(&c, &node3, 0, false, "internal/raft", &rpc, 3).await;
    assert_eq!(status, 200, "{v}");

    // An anonymous channel with the cluster secret: refused.
    let anon = anonymous(&c, 0);
    let (status, v) = peer_send(&c, &anon, 0, false, "internal/view", &view, 3).await;
    assert_eq!(status, 403, "{v}");

    // Nor through its own API: its forward to the app's leader is refused.
    let on3 = c.client(2);
    on3.use_session(alice.session().await.unwrap()).await;
    let read = on3
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "k" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await;
    assert!(read.is_err(), "{read:?}");
}

/// A replica that has not applied an approval yet asks the approved node to try again, and
/// answers it once it has. It serves nothing in between.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replica_behind_on_an_approval_answers_the_approved_node_once_it_has_it() {
    let c = split_cluster().await;
    let (alice, mut key, account, app, _bundle) = alices_app(&c).await;
    let org = running(&c, 0)
        .node
        .sys(|s| s.apps.records[&app].org.clone());
    let lagging = follower_of(&c, &org, Held::Root).await;
    let at_writer = c.client(1 - lagging);
    let _s = at_writer.sign_in(&mut key).await.unwrap();
    drop(alice);
    let node = &running(&c, lagging).node;
    let approved = |i: usize| {
        let holds = |s: &calimero_node::system::SystemState| {
            s.release_may_hold(&s.apps.records[&app], Some("2.0.0"))
        };
        running(&c, i).node.sys(holds)
    };
    let dir = node.config.data_dir.clone();
    calimero_log::testing::hold_apply(&dir, SYSTEM_GROUP);
    let _ok = at_writer
        .orgs()
        .release_approval(&org, "2.0.0", Some(true), Some(&mut key))
        .await
        .unwrap();

    let node3 = as_node(&c, 2, lagging);
    let caller = Caller::Account { account };
    let view = ViewRequest::new(
        app.clone(),
        "get".into(),
        json!({ "key": "k" }),
        caller.clone(),
    );
    let view = serde_json::to_value(view).unwrap();
    let call = json!({
        "appId": app, "method": "set", "args": { "key": "k", "value": "x" }, "caller": caller,
    });
    let routes = [
        ("internal/view", &view),
        ("internal/call", &call),
        ("internal/storage", &json!({ "app": app })),
        ("internal/last-write", &json!({ "app": app })),
        ("internal/app-ready", &json!({ "appId": app })),
    ];
    let failures = || calimero_node::metrics::catch_up_failures_of("root");
    let before = failures();
    let asked = routes.map(|(path, body)| peer_send(&c, &node3, lagging, false, path, body, 3));
    let answers = futures_util::future::join_all(asked).await;
    assert!(
        failures() >= before + routes.len() as u64,
        "an operator sees that the node is behind"
    );
    assert!(!approved(lagging), "the replica must still be behind");
    for ((path, _), (status, v)) in routes.iter().zip(answers) {
        assert_eq!(
            (status, &v["error"]),
            (503, &json!("UNAVAILABLE")),
            "{path}: {v}"
        );
    }

    calimero_log::testing::release_apply(&dir, SYSTEM_GROUP);
    let (status, v) = peer_send(&c, &node3, lagging, false, "internal/view", &view, 3).await;
    assert_eq!((status, &v["result"]), (200, &json!("v1")), "{v}");
}

/// A node that has not applied the approval of its own release yet, as one that just joined,
/// catches up before it sends a person to another node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_behind_on_its_own_approval_signs_the_person_in_once_it_has_it() {
    let c = split_cluster().await;
    let (alice, mut key, account, app, _bundle) = alices_app(&c).await;
    let org = running(&c, 0)
        .node
        .sys(|s| s.apps.records[&app].org.clone());
    let node = &running(&c, 2).node;
    let approved = || node.sys(|s| s.release_may_serve_account(&account, "2.0.0"));
    harness::poll::eventually(harness::poll::EVENTUALLY, "it knows her", || async {
        (!approved()).then_some(()).ok_or("not yet")
    })
    .await;
    let dir = node.config.data_dir.clone();
    calimero_log::testing::hold_apply(&dir, SYSTEM_GROUP);
    let _ok = alice
        .orgs()
        .release_approval(&org, "2.0.0", Some(true), Some(&mut key))
        .await
        .unwrap();
    let on3 = c.client(2);
    let caught_up = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!approved(), "the node must still be behind");
        calimero_log::testing::release_apply(&dir, SYSTEM_GROUP);
    };
    let (signed_in, ()) = tokio::join!(on3.sign_in(&mut key), caught_up);
    let _session = signed_in.unwrap();
}

/// A node that is behind on root asks a node registered meanwhile to try again, also when it passes
/// on an operator's request, and answers it once it has the registration. It refuses one that
/// nobody registered.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_behind_on_a_registration_answers_the_new_node_once_it_has_it() {
    let mut c = Cluster::start(3).await;
    let behind = 1 + usize::from(running(&c, 1).node.system.status().is_leader);
    let url = c.urls[behind].clone();
    calimero_node::testing::hold_raft(&url, SYSTEM_GROUP, true);
    let new = c.join().await;
    let id = new as u64 + 1;
    let channel = as_node(&c, new, behind);
    let (path, body) = ("internal/usage/today", json!({ "day": 0 }));
    let ask = |claimed| peer_send(&c, &channel, behind, false, path, &body, claimed);
    let relay = || {
        let request = reqwest::Client::new().get(format!("{url}ops/pools"));
        let request = request.header("x-calimero-relay-operator", "1");
        passed_on(&c, &channel, request, id)
    };
    let (status, v) = ask(id).await;
    let relayed = relay().await;
    let (take, request) = ("internal/account/take", json!({ "id": "none" }));
    let (taking, taken) = peer_send(&c, &channel, behind, false, take, &request, id).await;
    assert!(!running(&c, behind).node.is_peer(id), "still behind");
    assert_eq!((status, &v["error"]), (503, &json!("UNAVAILABLE")), "{v}");
    assert_eq!(
        (taking, &taken["error"]),
        (503, &json!("UNAVAILABLE")),
        "{taken}"
    );
    assert!(asks_again(&relayed), "{relayed:?}");

    calimero_node::testing::hold_raft(&url, SYSTEM_GROUP, false);
    let _pools = served(relay).await;
    harness::poll::eventually(harness::poll::EVENTUALLY, "it is answered", || async {
        let (status, v) = ask(id).await;
        assert_ne!(status, 403, "{v}");
        (status == 200).then_some(()).ok_or(status)
    })
    .await;
    harness::poll::eventually(harness::poll::EVENTUALLY, "nobody's is refused", || async {
        let (status, _) = ask(id + 1).await;
        (status == 403).then_some(()).ok_or(status)
    })
    .await;
}

/// Refusals in turn ask root's leader at most once per [`REFUSAL_ROUND_EVERY`].
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn refusals_in_turn_ask_roots_leader_at_a_bounded_rate() {
    let c = split_cluster().await;
    let (_alice, _key, _account, app, _bundle) = alices_app(&c).await;
    let node3 = as_node(&c, 2, 0);
    let began = std::time::Instant::now();
    for app in [app.as_str(), "no-such-app", app.as_str(), "no-such-app"] {
        let body = json!({ "app": app });
        let (status, v) = peer_send(&c, &node3, 0, false, "internal/storage", &body, 3).await;
        assert_eq!(status, 403, "{v}");
    }
    assert!(
        began.elapsed() >= REFUSAL_ROUND_EVERY * 3,
        "{:?}",
        began.elapsed()
    );
}

/// The usage routes judge the caller as every other internal route does: an
/// identified sealed session from the node whose address attests its key, not
/// only the cluster secret.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_usage_routes_answer_identified_peers_only() {
    let c = split_cluster().await;
    let (_alice, _key, _account, app, _bundle) = alices_app(&c).await;
    let routes = [
        ("internal/usage", json!({ "app": app })),
        ("internal/usage/today", json!({ "day": 0 })),
    ];
    let peer = as_node(&c, 1, 0);
    let anon = anonymous(&c, 0);
    for (path, body) in &routes {
        let (status, v) = peer_send(&c, &peer, 0, false, path, body, 2).await;
        assert_eq!(status, 200, "{path}: {v}");
        let (status, v) = peer_send(&c, &anon, 0, false, path, body, 2).await;
        assert_eq!(status, 403, "{path} over an anonymous channel: {v}");
        // Claiming another node's id: its address attests another key.
        let (status, v) = peer_send(&c, &peer, 0, false, path, body, 3).await;
        assert_eq!(status, 403, "{path} claiming node 3: {v}");
    }
}

/// A consent request's result is read by an identified peer only: the cluster secret over an
/// anonymous channel, which anyone who ever held the secret can open, reads none.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_consent_result_route_answers_identified_peers_only() {
    let c = split_cluster().await;
    let ask = json!({ "id": "no-such-request", "account": "no-such-account" });
    let path = "internal/consent/result";
    let (status, v) = peer_send(&c, &anonymous(&c, 0), 0, false, path, &ask, 2).await;
    assert_eq!(status, 403, "over an anonymous channel: {v}");
    let (status, v) = peer_send(&c, &as_node(&c, 1, 0), 0, false, path, &ask, 3).await;
    assert_eq!(status, 403, "claiming node 3: {v}");
    // An identified peer is judged on what it asks: no such request.
    let (status, v) = peer_send(&c, &as_node(&c, 1, 0), 0, false, path, &ask, 2).await;
    assert_ne!(status, 403, "{v}");
}

// ---------------------------------------------------------- decision proofs

/// Three nodes, of which the third started again and has no room for the quotes that attest it.
async fn a_node_not_attested_yet() -> (Cluster, Client) {
    let mut c = Cluster::start(3).await;
    let (alice, _key) = signed_up(&c, 0, "alice").await;
    calimero_node::testing::busy_attestation(&c.urls[2], true);
    c.restart(2).await;
    (c, alice)
}

/// What is answered to `request` that node `claimed` passes on for a client over `channel`.
pub(crate) async fn passed_on(
    c: &Cluster,
    channel: &SealedClient,
    request: reqwest::RequestBuilder,
    claimed: u64,
) -> reqwest::Response {
    let request = request
        .header("x-cluster-auth", running(c, 0).node.cluster_secret())
        .header("x-calimero-node", claimed.to_string());
    channel.execute(request.build().unwrap()).await.unwrap()
}

/// Whether `answer` asks for the request again in a second.
pub(crate) fn asks_again(answer: &reqwest::Response) -> bool {
    let wait = answer.headers().get("retry-after");
    answer.status() == 503 && wait.is_some_and(|w| w == "1")
}

/// What `ask` is answered in the end: node 1 may still catch up with the cluster when it can attest
/// node 3, and says so with a `503`.
pub(crate) async fn served<F>(ask: impl Fn() -> F) -> Value
where
    F: std::future::Future<Output = reqwest::Response>,
{
    harness::poll::eventually(harness::poll::EVENTUALLY, "the request is served", || {
        let asked = ask();
        async { asked.await.error_for_status()?.json().await }
    })
    .await
}

/// The operator's request a relaying node vouches for is asked for again while that node cannot be
/// attested, and answered once it is. A vouch under another node's name counts for nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_operators_request_waits_for_the_relaying_nodes_attestation() {
    let (c, _alice) = a_node_not_attested_yet().await;
    let node3 = as_node(&c, 2, 0);
    let asked = |claimed| {
        let url = format!("{}ops/pools", c.urls[0]);
        let request = reqwest::Client::new().get(url);
        let request = request.header("x-calimero-relay-operator", "1");
        passed_on(&c, &node3, request, claimed)
    };
    assert!(asks_again(&asked(3).await));
    assert_eq!(asked(2).await.status(), 403);
    calimero_node::testing::busy_attestation(&c.urls[2], false);
    let _pools = served(|| asked(3)).await;
}

/// An instance is made in the organization the relaying node chose, and none is made while that
/// node cannot be attested.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_chosen_organization_waits_for_the_relaying_nodes_attestation() {
    let (c, alice) = a_node_not_attested_yet().await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .unwrap()
        .org_id;
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    // In two organizations, so that none is taken unless one is named.
    let _other = alice.orgs().create("Other", None, None).await.unwrap();
    let token = alice.session().await.unwrap().session_token;
    let node3 = as_node(&c, 2, 0);
    let create = || {
        let request = reqwest::Client::new()
            .post(format!("{}apps", c.urls[0]))
            .bearer_auth(&token)
            .header("x-calimero-relay-org", &org)
            .json(&json!({ "name": "kv", "bundle": bundle }));
        passed_on(&c, &node3, request, 3)
    };
    assert!(asks_again(&create().await));
    assert!(running(&c, 0).node.sys(|s| s.apps.records.is_empty()));
    calimero_node::testing::busy_attestation(&c.urls[2], false);
    let v = served(create).await;
    let made = v["appId"].as_str().unwrap();
    let of = running(&c, 0)
        .node
        .sys(|s| s.apps.records[made].org.clone());
    assert_eq!(of, org);
}

/// The node that leads organization `org`'s tenant group.
async fn org_leader(c: &Cluster, org: &str) -> usize {
    for _ in 0..100 {
        if let Some(i) =
            (0..c.nodes.len()).find(|i| c.nodes[*i].as_ref().is_some_and(|r| r.node.leads_org(org)))
        {
            return i;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("no leader of the organization's group");
}

/// Append `cmd` to the system log directly, as a system leader's own code
/// would (decision 7: an unapproved node may lead the system group), and read
/// what `apply` answered.
async fn append(c: &Cluster, cmd: &Value) -> Result<Value, String> {
    crate::harness::append_routed(c, cmd).await
}

/// A consent as the API logs it: `pk`'s assertion over the statement.
fn consent(pk: &mut SoftAuthenticator, subject: &str, method: &str, args: &Value) -> Value {
    let statement = calimero_node::proof::Statement::new(subject, method, args);
    let challenge = statement.challenge().unwrap();
    serde_json::to_value(calimero_node::proof::Consent {
        statement,
        assertion: pk.assert(&challenge),
        at: 0,
    })
    .unwrap()
}

/// Every node's view of alice's approvals (her app's organization's, made with it) and
/// her app's owner; `None` on a node that does not hold the app yet.
fn decisions(c: &Cluster, app: &str) -> Vec<Option<(Value, String)>> {
    c.nodes
        .iter()
        .flatten()
        .map(|r| {
            r.node.sys(|s| {
                let app = s.apps.records.get(app)?;
                let org = s.orgs.records.get(&app.org)?;
                Some((json!(org.approved_releases), app.owner.clone()))
            })
        })
        .collect()
}

/// Before, `apply` discarded the consent (`consent: _`) and trusted `actor`:
/// any node could log `SetReleaseApproval { actor: <the owner>, approved }`
/// for its own release. Now the decision applies only with the actor's own
/// passkey assertion over exactly that decision, once, on every node,
/// whoever proposed it: the leader's own log or a peer's `internal/system`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn forged_decisions_are_refused_where_they_apply_on_every_node() {
    let c = split_cluster().await;
    let (_alice, mut alice_pk, alice, app, bundle) = alices_app(&c).await;
    let (bob_client, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let bob = bob_client.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let on_every_node = |approved: Value| vec![Some((approved, alice.clone())); 3];
    let before = on_every_node(json!(["1.0.0"]));
    harness::poll::settles(
        harness::poll::EVENTUALLY,
        "every node's approvals and owner",
        before.clone(),
        || async { decisions(&c, &app) },
    )
    .await;

    let mine = c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .sys(|s| s.apps.records[&app].org.clone());
    let approve = |consent: Value| {
        json!({
            "op": "setReleaseApproval", "args": { "scope": { "kind": "org", "org": mine },
            "version": "2.0.0", "approved": true, "actor": alice, "consent": consent }
        })
    };
    let subject = format!("org:{mine}");
    let args = json!({ "version": "2.0.0" });
    let refused = [
        ("no consent", approve(Value::Null)),
        (
            "bob's passkey",
            approve(consent(&mut bob_pk, &subject, "__approve_release", &args)),
        ),
        (
            "another release",
            approve(consent(
                &mut alice_pk,
                &subject,
                "__approve_release",
                &json!({ "version": "3.0.0" }),
            )),
        ),
        (
            "a withdrawal",
            approve(consent(
                &mut alice_pk,
                &subject,
                "__withdraw_release",
                &args,
            )),
        ),
        (
            "an upgrade without consent",
            json!({
                "op": "upgradeApp", "args": { "app_id": app, "bundle": bundle, "by_operator": false,
                "actor": alice, "consent": null }
            }),
        ),
        (
            "a transfer without consent",
            json!({ "op": "transferApp", "args": { "app_id": app, "to": bob, "actor": alice, "consent": null } }),
        ),
        (
            "a transfer with bob's passkey",
            json!({
                "op": "transferApp", "args": { "app_id": app, "to": bob, "actor": alice,
                "consent": consent(&mut bob_pk, &app, "__transfer", &json!({ "to": bob })) }
            }),
        ),
    ];
    for (what, cmd) in &refused {
        let e = append(&c, cmd).await.unwrap_err();
        assert!(!e.is_empty(), "{what}");
    }
    // Proposed by node 3 through a peer's route to the leader of the organization's group,
    // where it applies (the groups' leaders spread over the voters): refused there.
    let org_leader = org_leader(&c, &mine).await;
    let node3 = as_node(&c, 2, org_leader);
    let (status, v) = peer_send(
        &c,
        &node3,
        org_leader,
        false,
        "internal/system",
        &approve(Value::Null),
        3,
    )
    .await;
    assert_eq!(status, 400, "{v}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(decisions(&c, &app), before, "nothing applied anywhere");

    // Alice's own consent over exactly this decision applies, once.
    let real = approve(consent(&mut alice_pk, &subject, "__approve_release", &args));
    let _ok = append(&c, &real).await.unwrap();
    let e = append(&c, &real).await.unwrap_err();
    assert!(e.contains("used already"), "{e}");
    harness::poll::settles(
        harness::poll::EVENTUALLY,
        "every node's approvals and owner",
        on_every_node(json!(["1.0.0", "2.0.0"])),
        || async { decisions(&c, &app) },
    )
    .await;
}

/// Every node's view of `account`'s passkeys and `org`'s members; `None` on a node that
/// does not hold both yet.
fn credentials_and_members(c: &Cluster, account: &str, org: &str) -> Vec<Option<(usize, Value)>> {
    c.nodes
        .iter()
        .flatten()
        .map(|r| {
            r.node.sys(|s| {
                let account = s.accounts.records.get(account)?;
                let org = s.orgs.records.get(org)?;
                Some((account.passkeys.len(), json!(org.members)))
            })
        })
        .collect()
}

/// Before, a system leader (decision 7: possibly a node on an unapproved
/// release) could log `AddPasskey` for any account with a credential of its
/// own, make itself an organization's owner with `SetOrgRole`, or redeem any
/// invite for its own account by naming the hash the log kept. Now a passkey
/// is added only with a passkey the account already has, a role only with
/// the actor's passkey consent, and an invite is redeemed only with a
/// signature by the token's own key, which the log never holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn forged_credentials_memberships_and_redemptions_are_refused() {
    use calimero_node::system::SystemCmd;
    let c = split_cluster().await;
    let (alice_client, mut alice_pk, alice, _app, _bundle) = alices_app(&c).await;
    let (bob_client, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let bob = bob_client.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let org = alice_client
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = alice_client
        .orgs()
        .invite_create(
            &org,
            typed(json!({ "role": "member" })),
            Some(&mut alice_pk),
        )
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let invite_key = calimero_node::proof::invite_key(&token);
    // Node 0 reads its own replica of the organization's tenant group, which applies the
    // invite once the tenant's leader replicates it to it.
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the log keeps the token's public key",
        || {
            running(&c, 0)
                .node
                .sys_org(&org, |s| s.orgs.invites.contains_key(&invite_key))
        },
    )
    .await;
    let before = vec![Some((1, json!({ alice.as_str(): "owner" }))); 3];
    harness::poll::settles(
        harness::poll::EVENTUALLY,
        "every node's passkeys and members",
        before.clone(),
        || async { credentials_and_members(&c, &alice, &org) },
    )
    .await;

    // The leader's own passkey for alice's account.
    let mut theirs = SoftAuthenticator::new("localhost", harness::ORIGIN);
    let rp = calimero_identity::RelyingParty {
        id: "localhost".into(),
        origins: vec![harness::ORIGIN.into()],
        require_uv: false,
    };
    let challenge = calimero_identity::random::<32>();
    let credential =
        calimero_identity::verify_registration(&rp, &challenge, &theirs.register(&challenge))
            .unwrap();
    let args = json!({ "credentialId": credential.id, "publicKey": credential.public_key });
    let subject = format!("account:{alice}");
    let add = |consent: Value| SystemCmd::AddPasskey {
        at: 0,
        account: alice.clone(),
        credential: credential.clone(),
        consent,
    };
    let make_owner = |consent: Value| SystemCmd::SetOrgRole {
        org: org.clone(),
        account: bob.clone(),
        role: calimero_node::types::OrgRole::Owner,
        actor: alice.clone(),
        consent,
        member: None,
    };
    let owner_args = json!({ "account": bob, "role": "owner" });
    let now = calimero_node::types::now_secs();
    let redeem = |signature: String| SystemCmd::RedeemInvite {
        invite_key: invite_key.clone(),
        account: bob.clone(),
        now,
        signature,
        org: None,
        redeemer: None,
    };
    let refused = [
        ("a passkey without consent", add(Value::Null)),
        (
            "a passkey approved by itself",
            add(consent(&mut theirs, &subject, "__add_passkey", &args)),
        ),
        (
            "a passkey approved by bob",
            add(consent(&mut bob_pk, &subject, "__add_passkey", &args)),
        ),
        ("an owner without consent", make_owner(Value::Null)),
        (
            "an owner by bob's own consent",
            make_owner(consent(
                &mut bob_pk,
                &format!("org:{org}"),
                "__set_org_role",
                &owner_args,
            )),
        ),
        (
            "an owner by a consent to another role",
            make_owner(consent(
                &mut alice_pk,
                &format!("org:{org}"),
                "__set_org_role",
                &json!({ "account": bob, "role": "member" }),
            )),
        ),
        ("a redemption without a signature", redeem(String::new())),
        (
            "a redemption signed with another key",
            redeem(calimero_node::proof::sign_invite_redeem(
                "inv_guess",
                &bob,
                now,
            )),
        ),
    ];
    for (what, cmd) in &refused {
        let e = append(&c, &serde_json::to_value(cmd).unwrap())
            .await
            .unwrap_err();
        assert!(!e.starts_with("malformed"), "{what}: {e}");
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        credentials_and_members(&c, &alice, &org),
        before,
        "nothing applied anywhere"
    );

    // The invite still works through a node the token was given to.
    let joined = bob_client
        .orgs()
        .invite_redeem(&token)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(joined["org"], json!(org), "{joined}");
}

/// What every node holds of alice's sign-ins and keys: her passkey's
/// counter, whether a refresh token is kept under `hash`, whether her API key
/// `key_id` is live, and whether `account` exists; `None` on a node without her account yet.
fn sign_ins(
    c: &Cluster,
    alice: &str,
    tokens: &[&str],
    key_id: &str,
    account: &str,
) -> Vec<Option<Value>> {
    c.nodes
        .iter()
        .flatten()
        .map(|r| {
            // A session lives in its session group, which the token names; root keeps none.
            let refresh: Vec<_> = tokens
                .iter()
                .map(|t| {
                    r.node.refresh_sys(t, |s| {
                        s.sessions
                            .refresh
                            .get(&refresh_hash(t))
                            .map(|r| r.account.clone())
                    })
                })
                .collect();
            r.node.sys(|s| {
                let alice = s.accounts.records.get(alice)?;
                Some(json!({
                    "counter": alice.passkeys[0].sign_count,
                    "refresh": refresh,
                    "key": s.accounts.api_keys.values().any(|k| k.key_id == key_id),
                    "account": s.accounts.records.contains_key(account),
                }))
            })
        })
        .collect()
}

/// The hash the log keeps a refresh token under.
fn refresh_hash(token: &str) -> String {
    calimero_identity::b64url(&calimero_identity::sha256(token.as_bytes()))
}

/// Before, a system leader (decision 7: possibly a node on an unapproved
/// release) could log, without any proof: a refresh token of its own for any
/// account (`CreateRefresh`), then exchange it for a session on an honest
/// node; the exchange of a victim's refresh token for one of its own
/// (`UseRefresh`), taking the session over; a passkey's counter at its
/// maximum (`SetSignCount`), locking the passkey out; the revocation of
/// anyone's API key (`RevokeApiKey`); and an account holding a victim's new
/// credential under an id and a release it picks (`CreateAccount`), so the
/// victim's sign-up is refused and their passkey opens the leader's account.
/// Now each carries the proof its maker can give, and every node refuses it
/// without.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn forged_sessions_counters_key_revocations_and_accounts_are_refused() {
    let c = split_cluster().await;
    let (alice_client, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let alice = alice_client.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let (key_id, _key) = alice_client
        .auth()
        .apikey_create(typed(json!({ "label": "ci" })), Some(&mut alice_pk))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let alices_refresh = alice_client.session().await.unwrap().refresh_token;
    let session = running(&c, 0).node.refresh_sys(&alices_refresh, |s| {
        s.sessions
            .refresh
            .get(&refresh_hash(&alices_refresh))
            .unwrap()
            .session
            .clone()
    });
    let theirs = "rt_the_leaders_own";
    let also_theirs = "rt_the_leaders_next";
    let mut victim = SoftAuthenticator::new("localhost", harness::ORIGIN);
    let rp = calimero_identity::RelyingParty {
        id: "localhost".into(),
        origins: vec![harness::ORIGIN.into()],
        require_uv: false,
    };
    let challenge = calimero_identity::random::<32>();
    let victims =
        calimero_identity::verify_registration(&rp, &challenge, &victim.register(&challenge))
            .unwrap();
    let tokens = [theirs, also_theirs, alices_refresh.as_str()];
    let passkey: Value = serde_json::from_str(&alice_pk.to_json()).unwrap();
    let before = vec![
        Some(json!({
            "counter": passkey["counter"], "refresh": [null, null, alice], "key": true, "account": false,
        }));
        3
    ];
    harness::poll::settles(
        harness::poll::EVENTUALLY,
        "every node's sign-ins and keys",
        before.clone(),
        || async { sign_ins(&c, &alice, &tokens, &key_id, "made-by-the-leader") },
    )
    .await;

    let expires = calimero_node::types::now_secs() + 3600;
    let record = json!({
        "account": alice, "session": session, "expiresAt": expires,
        "passkey": alice_pk.credential_id(),
    });
    let forged = [
        (
            "a refresh token of the leader's own for alice",
            json!({ "op": "createRefresh", "args": { "hash": refresh_hash(theirs), "record": record } }),
        ),
        (
            "alice's refresh token exchanged for the leader's",
            json!({
                "op": "useRefresh", "args": { "old_hash": refresh_hash(&alices_refresh),
                "new_hash": refresh_hash(also_theirs), "record": record,
                "now": calimero_node::types::now_secs() }
            }),
        ),
        (
            "alice's passkey counter at its maximum",
            json!({ "op": "setSignCount", "args": { "credential_id": alice_pk.credential_id(), "count": u32::MAX } }),
        ),
        (
            "alice's API key revoked",
            json!({ "op": "revokeApiKey", "args": { "key_id": key_id, "actor": alice } }),
        ),
        (
            "an account for the victim's new passkey, on the leader's release",
            json!({ "op": "createAccount", "args": { "account": {
                "accountId": "made-by-the-leader", "name": "victim", "createdAt": 0,
                "passkeys": [victims], "approvedReleases": ["2.0.0"],
            } } }),
        ),
    ];
    for (what, cmd) in &forged {
        let e = append(&c, cmd).await.unwrap_err();
        assert!(!e.starts_with("malformed"), "{what}: {e}");
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        sign_ins(&c, &alice, &tokens, &key_id, "made-by-the-leader"),
        before,
        "nothing applied anywhere"
    );

    // The leader's tokens open nothing; alice's own still refreshes, her
    // passkey still signs in, and the victim's sign-up goes through.
    for token in [theirs, also_theirs] {
        let e = c
            .client(0)
            .auth()
            .refresh(token, None, None)
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some("UNAUTHENTICATED"), "{e}");
    }
    let _s = alice_client.refresh().await.unwrap();
    let _s = c.client(1).sign_in(&mut alice_pk).await.unwrap();
    let _s = c.client(1).sign_up(&mut victim, "victim").await.unwrap();
}

/// The later decisions carry their proofs too, checked
/// where they apply: binding a package's key to an organization needs a
/// passkey consent of an `APPROVE_RELEASES` holder over that key's binding
/// generation; a release deadline needs the operator's signature; a
/// publisher's upgrade run needs its consent over that package and version.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn forged_bindings_deadlines_and_publisher_runs_are_refused() {
    use calimero_node::system::{publisher_binding_message, PublisherProof, SystemCmd};
    use ed25519_dalek::Signer;
    let c = Cluster::start(3).await;
    let (alice_client, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let alice = alice_client.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let (_bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let org = alice_client
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();

    // A publisher key's own signature over the binding: valid, so only the
    // consent decides.
    let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let signer = calimero_bundle::derive_signer_id_did_key(&key.verifying_key().to_bytes());
    let message = publisher_binding_message(&c.name, &org, &signer, 0);
    let bind = |consent: Value| {
        serde_json::to_value(SystemCmd::BindPublisher {
            signer_id: signer.clone(),
            org: org.clone(),
            cluster: c.name.clone(),
            proof: PublisherProof {
                public_key: calimero_identity::b64url(&key.verifying_key().to_bytes()),
                signature: calimero_identity::b64url(&key.sign(&message).to_bytes()),
            },
            actor: alice.clone(),
            consent,
            standing: None,
        })
        .unwrap()
    };
    let subject = format!("org:{org}");
    let args = json!({ "signerId": signer, "generation": 0 });
    for (what, cmd) in [
        ("no consent", bind(Value::Null)),
        (
            "bob's passkey",
            bind(consent(&mut bob_pk, &subject, "__bind_publisher", &args)),
        ),
        (
            "another generation",
            bind(consent(
                &mut alice_pk,
                &subject,
                "__bind_publisher",
                &json!({ "signerId": signer, "generation": 1 }),
            )),
        ),
        (
            "another organization",
            bind(consent(
                &mut alice_pk,
                "org:other",
                "__bind_publisher",
                &args,
            )),
        ),
    ] {
        let e = append(&c, &cmd).await.unwrap_err();
        assert!(!e.is_empty(), "{what}");
    }
    assert!(
        running(&c, 0)
            .node
            .sys(|s| s.packages.publishers.is_empty()),
        "nothing bound"
    );
    let real = bind(consent(&mut alice_pk, &subject, "__bind_publisher", &args));
    let _ok = append(&c, &real).await.unwrap();
    let e = append(&c, &real).await.unwrap_err();
    assert!(e.contains("used already"), "{e}");

    // A deadline without the operator's signature, or with one over another
    // deadline: refused where it applies.
    let deadline = |after: Option<u64>, proof: Value| {
        serde_json::to_value(SystemCmd::SetReleaseDeadline {
            version: "2.0.0".into(),
            after,
            proof,
        })
        .unwrap()
    };
    assert!(append(&c, &deadline(Some(1), Value::Null)).await.is_err());
    let operator = ed25519_dalek::SigningKey::from_bytes(&harness::OPERATOR_SEED);
    let signed = |after: Option<u64>| {
        let statement = harness::operator_statement(
            "cluster",
            "__release_deadline",
            &json!({ "version": "2.0.0", "after": after }),
        );
        let signature = operator.sign(&statement.operator_message(&c.name));
        json!({
            "subject": statement.subject, "method": statement.method,
            "args": statement.args, "nonce": statement.nonce,
            "signature": hex::encode(signature.to_bytes()),
        })
    };
    assert!(append(&c, &deadline(Some(1), signed(Some(2))))
        .await
        .is_err());
    assert!(running(&c, 0)
        .node
        .sys(|s| s.approvals.release_deadlines.is_empty()));
    // Through the Ops API: the token alone gets the bytes to sign.
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let e = ops
        .ops()
        .release_deadline("2.0.0", Some("2999-01-01T00:00:00Z"), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("OPERATOR_SIGNATURE_REQUIRED"), "{e}");
    let _ok = harness::ops_signed(
        &ops,
        "ops/releases/2.0.0/deadline",
        json!({ "after": "2999-01-01T00:00:00Z" }),
    )
    .await
    .unwrap();

    // A publisher's run over every instance of a package, started without
    // the publisher's consent or with one over another version: refused.
    let run = |version: &str, consent: Value| {
        json!({
            "op": "startUpgradeRun", "args": { "org": org, "consent": consent,
            "run": {
                "runId": format!("r-{version}"), "package": "com.test.p", "version": version,
                "team": null, "cascade": false, "by": alice, "startedAt": 1,
                "apps": [], "done": [], "failed": {}, "finished": false,
            } }
        })
    };
    let published =
        |version: &str| json!({ "package": "com.test.p", "version": version, "migrate": null });
    assert!(append(&c, &run("1.1.0", Value::Null)).await.is_err());
    let other = consent(
        &mut alice_pk,
        &subject,
        "__upgrade_published",
        &published("1.2.0"),
    );
    assert!(append(&c, &run("1.1.0", other)).await.is_err());
    let real = consent(
        &mut alice_pk,
        &subject,
        "__upgrade_published",
        &published("1.1.0"),
    );
    let _ok = append(&c, &run("1.1.0", real)).await.unwrap();
}

// ---------------------------------------------------------------- operator

/// Where the operator holds release approvals, its decisions carry its
/// signature (Ed25519, the key recorded at genesis). Before, any node could
/// log `SetOperatorRelease` for its own release with no proof at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn operator_decisions_need_the_operator_signature() {
    use ed25519_dalek::Signer;
    let operator = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let public = hex::encode(operator.verifying_key().to_bytes());
    let c = Cluster::start_with(3, |cfg| {
        cfg.governance.releases = calimero_node::system::Authority::Operator;
        cfg.operator_key = Some(public.clone());
    })
    .await;
    let recorded = running(&c, 0)
        .node
        .sys(|s| s.fleet.operator_key.clone())
        .unwrap();
    assert_eq!(recorded.key, public);
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;

    // The ops token alone is not enough: the node names what to sign.
    let e = ops.ops().release("2.0.0", None, None).await.unwrap_err();
    assert_eq!(e.code(), Some("OPERATOR_SIGNATURE_REQUIRED"), "{e}");
    let d = e.details().unwrap().clone();
    let message = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        d["message"].as_str().unwrap(),
    )
    .unwrap();
    let statement = calimero_node::proof::Statement {
        subject: "cluster".into(),
        method: "__approve_release".into(),
        args: d["args"].as_str().unwrap().into(),
        nonce: d["nonce"].as_str().unwrap().into(),
    };
    assert_eq!(
        statement.operator_message(&c.name),
        message,
        "the documented format"
    );

    // A signature by another key: refused.
    let other = ed25519_dalek::SigningKey::from_bytes(&[8; 32]);
    let e = ops
        .transport()
        .json(Request::new(Method::POST, "ops/releases").json(
            json!({ "version": "2.0.0", "operatorProof": {
                "nonce": d["nonce"], "signature": hex::encode(other.sign(&message).to_bytes()),
            } }),
        ))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_OPERATOR_SIGNATURE"), "{e}");

    // Logged directly, without or with a wrong proof: refused at apply.
    let forged = |proof: Value| json!({ "op": "setOperatorRelease", "args": { "version": "2.0.0", "approved": true, "proof": proof } });
    assert!(append(&c, &forged(Value::Null)).await.is_err());
    let wrong = json!({
        "subject": "cluster", "method": "__approve_release", "args": d["args"],
        "nonce": d["nonce"], "signature": hex::encode(other.sign(&message).to_bytes()),
    });
    assert!(append(&c, &forged(wrong)).await.is_err());
    assert!(running(&c, 0)
        .node
        .sys(|s| !s.approvals.operator_releases.contains("2.0.0")));

    // Signed by the operator: applied, once.
    let proof = json!({ "nonce": d["nonce"], "signature": hex::encode(operator.sign(&message).to_bytes()) });
    let _ok = ops
        .transport()
        .json(
            Request::new(Method::POST, "ops/releases")
                .json(json!({ "version": "2.0.0", "operatorProof": proof })),
        )
        .await
        .unwrap();
    let e = ops
        .transport()
        .json(
            Request::new(Method::POST, "ops/releases")
                .json(json!({ "version": "2.0.0", "operatorProof": proof })),
        )
        .await
        .unwrap_err();
    assert!(e.to_string().contains("used already"), "{e}");
    harness::poll::eventually(
        harness::poll::EVENTUALLY,
        "every node applied the operator's release",
        || async {
            let applied: Vec<bool> = c
                .nodes
                .iter()
                .flatten()
                .map(|r| {
                    r.node
                        .sys(|s| s.approvals.operator_releases.contains("2.0.0"))
                })
                .collect();
            if applied.iter().all(|a| *a) {
                Ok(())
            } else {
                Err(applied)
            }
        },
    )
    .await;
}

// ------------------------------------------------------------- session issuers

/// No key every node holds can mint a session: a node signs the sessions it
/// issues with its attested receipt key, and other nodes accept one only
/// where the issuer's release may serve the account and, for an app, hold the
/// app's data.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn sessions_signed_by_an_unapproved_node_reach_nothing() {
    let c = split_cluster().await;
    let (alice, mut key, account, app, _bundle) = alices_app(&c).await;
    let token = alice.session().await.unwrap().session_token;
    assert!(token.starts_with("v2."), "{token}");

    // Node 3 does not issue her a session: no other node would take it.
    let on3 = c.client(2);
    let e = on3.sign_in(&mut key).await.unwrap_err();
    assert!(matches!(e, calimero_client::Error::WrongNode { .. }), "{e}");
    // Its image can still sign whatever it likes with its own key: a token
    // for alice, as node 3 would mint it.
    // Without alice's refresh token, which a client would otherwise use on
    // the 401 and get a session an approved node signs.
    let mut minted = alice.session().await.unwrap();
    minted.refresh_token = String::new();
    minted.session_token = running(&c, 2)
        .node
        .mint_session(calimero_identity::SessionClaims {
            account: account.clone(),
            session: "forged".into(),
            expires_at: calimero_node::types::now_secs() + 600,
            passkey: None,
            app: None,
            origin: None,
            registration: String::new(),
            node: 0,
            key: String::new(),
        });
    let on1 = c.client(0);
    on1.use_session(minted.clone()).await;
    let e = on1.auth().me().await.unwrap_err();
    assert!(e.to_string().starts_with("401"), "{e}");
    let e = on1
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "x" })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("401"), "{e}");
    on3.use_session(minted.clone()).await;
    let e = on3.auth().me().await.unwrap_err();
    assert_eq!(e.code(), Some("WRONG_NODE"), "{e}");

    // Her session from node 1 works on every approved node.
    let on2 = c.client(1);
    on2.use_session(alice.session().await.unwrap()).await;
    assert_eq!(
        on2.auth().me().await.map(wire).unwrap()["accountId"],
        json!(account)
    );

    // A refresh node 3 may not serve is refused before the refresh token is
    // spent: the same token then works on an approved node (spent, it would
    // look like a stolen copy there and revoke the session).
    on3.use_session(alice.session().await.unwrap()).await;
    let e = on3.refresh().await.unwrap_err();
    assert!(matches!(e, calimero_client::Error::WrongNode { .. }), "{e}");
    // The same token, through an approved node: a session that node signed.
    let fresh = alice.refresh().await.unwrap();
    // A sign-in node 3 may not serve is refused before its challenge is spent:
    // the same ceremony then finishes on an approved node.
    let begin = on3
        .auth()
        .login_begin(None, None, None, None)
        .await
        .map(wire)
        .unwrap();
    let challenge =
        calimero_identity::from_b64url(begin["options"]["challenge"].as_str().unwrap()).unwrap();
    let finish = json!({
        "challengeId": begin["challengeId"],
        "assertion": calimero_client::Passkey::get(&mut key, &challenge),
    });
    let e = on3
        .transport()
        .json(Request::new(Method::POST, "auth/passkey/login/finish").json(finish.clone()))
        .await
        .unwrap_err();
    assert!(matches!(e, calimero_client::Error::WrongNode { .. }), "{e}");
    let signed_in = c
        .client(0)
        .auth()
        .login_finish(
            begin["challengeId"].as_str().unwrap(),
            calimero_client::Passkey::get(&mut key, &challenge),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(signed_in["accountId"], json!(account));
    assert!(
        fresh.session_token.starts_with("v2."),
        "{}",
        fresh.session_token
    );
    on2.use_session(fresh).await;
    assert_eq!(
        on2.auth().me().await.map(wire).unwrap()["accountId"],
        json!(account)
    );
}

/// Node 1 or 2 (node 3 runs the release the withdrawal excludes) that does not lead the group
/// `held` names: holding it holds back no leader.
async fn follower_of(c: &Cluster, org: &str, held: Held) -> usize {
    let mut found = None;
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "the organization's group has a leader",
        || {
            let leads = |i: usize| match held {
                Held::Root => running(c, i).node.system.status().is_leader,
                Held::Tenant => running(c, i).node.leads_org(org),
            };
            found = (0..3)
                .any(|i| running(c, i).node.leads_org(org))
                .then(|| (0..2).find(|i| !leads(*i)))
                .flatten();
            found.is_some()
        },
    )
    .await;
    let found = found.expect("a node that does not lead the group");
    common::another_leads_org(&c.nodes, found, org).await;
    found
}

/// Which group a node's applies are held back on.
#[derive(Clone, Copy)]
enum Held {
    Root,
    Tenant,
}

/// An organization approving 1.0.0 and 2.0.0 (node 3 runs 2.0.0) withdraws 2.0.0 while one
/// node, leading neither group, has not applied it. An app created through that node is
/// refused (503) and placed nowhere, never put on node 3 by what the node still holds; once
/// it catches up the app lands on nodes 1 and 2.
async fn create_through_a_lagging_node(held: Held) {
    let c = Cluster::start_with(3, |cfg| {
        cfg.tee_release = Some(if cfg.node_id == 3 { "2.0.0" } else { "1.0.0" }.into());
        cfg.read_wait = Duration::from_millis(500);
    })
    .await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ok = alice
        .orgs()
        .release_approval(&org, "2.0.0", Some(true), Some(&mut pk))
        .await
        .unwrap();
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let lagging = follower_of(&c, &org, held).await;
    let writer = (0..2).find(|i| *i != lagging).unwrap();
    let (at_lagging, at_writer) = (c.client(lagging), c.client(writer));
    let _s = at_lagging.sign_in(&mut pk).await.unwrap();
    let _s = at_writer.sign_in(&mut pk).await.unwrap();

    let node = &running(&c, lagging).node;
    let approves_2 = |n: &calimero_node::Node| match held {
        Held::Root => n.sys(|s| s.approved_for(&org).is_some_and(|a| a.contains("2.0.0"))),
        Held::Tenant => n.sys_org(&org, |s| {
            s.orgs.records[&org].approved_releases.contains("2.0.0")
        }),
    };
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "the node holds 2.0.0 as approved",
        || approves_2(node),
    )
    .await;
    let dir = node.config.data_dir.clone();
    let group = match held {
        Held::Root => SYSTEM_GROUP,
        Held::Tenant => node.sys(|s| s.tenant_groups[&org]),
    };
    calimero_log::testing::hold_apply(&dir, group);
    let _ok = at_writer
        .orgs()
        .release_approval(&org, "2.0.0", Some(false), Some(&mut pk))
        .await
        .unwrap();
    assert!(
        approves_2(node),
        "the node must still hold 2.0.0 as approved"
    );

    let body = || typed(json!({ "name": "kv", "bundle": bundle, "org": org }));
    let refused = at_lagging.apps().create(body()).await;
    assert!(
        refused
            .as_ref()
            .is_err_and(|e| e.to_string().starts_with("503")),
        "{:?}",
        refused.map(wire)
    );
    // A record the refused create wrote would reach the other nodes within this window.
    tokio::time::sleep(Duration::from_secs(1)).await;
    for i in (0..3).filter(|i| *i != lagging) {
        let placed: Vec<_> = running(&c, i).node.sys_org(&org, |s| {
            s.apps
                .records
                .values()
                .map(|a| a.replicas.clone())
                .collect()
        });
        assert!(
            placed.is_empty(),
            "node {i} holds app records on {placed:?}"
        );
    }

    calimero_log::testing::release_apply(&dir, group);
    let made = harness::poll::eventually(harness::poll::EVENTUALLY, "the create succeeds", || {
        let create = at_lagging.apps().create(body());
        async { create.await.map(wire) }
    })
    .await;
    let mut replicas: Vec<u64> = serde_json::from_value(made["replicas"].clone()).unwrap();
    replicas.sort_unstable();
    assert_eq!(
        replicas,
        vec![1, 2],
        "the unapproved node is placed nothing"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_is_not_placed_from_a_root_replica_that_cannot_catch_up() {
    create_through_a_lagging_node(Held::Root).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_is_not_placed_from_a_tenant_replica_that_cannot_catch_up() {
    create_through_a_lagging_node(Held::Tenant).await;
}
