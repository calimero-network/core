//! Release governance: approved releases, the approve-releases capability,
//! release deadlines and publishers' packages.

use super::*;
use crate::common::{finished_run, run_apps};

async fn strong_view(cl: &Client, app: &str, method: &str, args: Value) -> Value {
    cl.apps()
        .view(
            app,
            method,
            Some(args),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap()
        .result
}

async fn set(cl: &Client, app: &str, v: &str) -> Result<(), Box<calimero_client::Error>> {
    cl.apps()
        .call(
            app,
            "set",
            Some(json!({ "key": "k", "value": v })),
            None,
            None,
            None,
        )
        .await
        .map(drop)
        .map_err(Box::new)
}

/// The owner, not the operator, decides which mero-tee releases hold an app:
/// a node on a release the owner has not approved is placed nothing, cannot be
/// moved onto, and is sent no entries; approving lets it in, withdrawing stops
/// it again. Upgrades need the owner's passkey over the exact upgrade.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_releases_the_owner_approved_hold_an_apps_data() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it gives its nodes releases by id and asserts
    // where an app is placed.
    let c = Cluster::start_dense_with(3, |cfg| {
        // The operator rolled node 3 onto a new release.
        cfg.tee_release = Some(if cfg.node_id == 3 { "2.0.0" } else { "1.0.0" }.into());
    })
    .await;
    let (alice, mut key) = signed_up(&c, 0, "alice").await;
    // Her organization approves the release of the node she made it through.
    let mine = home_org(&alice).await;
    assert_eq!(
        alice.orgs().get(&mine, None, None).await.map(wire).unwrap()["approvedReleases"],
        json!(["1.0.0"])
    );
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

    // The operator cannot move the app onto it.
    let ops = |i: usize| {
        let client = c.client(i);
        async move {
            client.use_api_key("ops-secret").await;
            client
        }
    };
    let e = ops(0)
        .await
        .ops()
        .set_replicas(&app, typed(json!([1, 2, 3])), Some(&harness::operator_sign))
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("403"), "{e}");

    // An upgrade needs the owner's passkey over this upgrade.
    let e = alice
        .apps()
        .upgrade(&app, typed(json!({ "bundle": bundle })), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("CONFIRM_REQUIRED"), "{e}");
    let (bob, _bob_key) = signed_up(&c, 1, "bob").await;
    let e = bob
        .apps()
        .upgrade(&app, typed(json!({ "bundle": bundle })), None)
        .await
        .unwrap_err();
    assert!(
        e.to_string().starts_with("403") || e.to_string().starts_with("404"),
        "{e}"
    );

    // The owner approves 2.0.0: now the app may move there, and node 3 serves it.
    let _ok = alice
        .orgs()
        .release_approval(&home_org(&alice).await, "2.0.0", None, Some(&mut key))
        .await
        .map(wire)
        .unwrap();
    let leader = c.app_leader(&app).unwrap();
    let _moved = ops(leader)
        .await
        .ops()
        .set_replicas(&app, typed(json!([1, 2, 3])), Some(&harness::operator_sign))
        .await
        .unwrap();
    let session = alice.session().await.unwrap();
    let on3 = c.client(2);
    on3.use_session(session).await;
    harness::poll::eventually(
        harness::poll::EVENTUALLY,
        "node 3 caught up once approved",
        || async {
            let v = on3
                .apps()
                .view(
                    &app,
                    "get",
                    Some(json!({ "key": "k" })),
                    Some(ViewsRequestConsistency::Stale),
                    Some(0),
                )
                .await
                .map_err(|e| e.to_string())?;
            if v.result == json!("v1") {
                Ok(())
            } else {
                Err(v.result.to_string())
            }
        },
    )
    .await;

    // Withdrawn again: node 3 is sent nothing new.
    let _ok = alice
        .orgs()
        .release_approval(&mine, "2.0.0", Some(false), Some(&mut key))
        .await
        .map(wire)
        .unwrap();
    let _ = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "v2" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let v = on3
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "k" })),
            Some(ViewsRequestConsistency::Stale),
            Some(0),
        )
        .await
        .unwrap();
    assert_eq!(v.result, json!("v1"), "the new write never reached node 3");
}

/// The cluster key opens every app's data at rest, so a registered node on a
/// new release gets it only once every app's approver approved that release;
/// until then it waits. A node on a release the delivering node runs itself is
/// given it whatever was withdrawn: that image holds the key already.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_cluster_key_goes_only_to_releases_every_apps_approver_approved() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it gives its nodes releases by id.
    let mut c = Cluster::start_dense_with(3, |cfg| cfg.tee_release = Some("1.0.0".into())).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let (alices, bobs) = (home_org(&alice).await, home_org(&bob).await);
    for who in [&alice, &bob] {
        let _app = deploy(who, "kv", kv_wasm(), json!({})).await;
    }

    let starting = c
        .start_registered(1, |cfg| cfg.tee_release = Some("2.0.0".into()))
        .await;
    still_waits_for_the_key(&c.name, &c.client(0), &starting[0], "nobody approved").await;
    let _ok = alice
        .orgs()
        .release_approval(&alices, "2.0.0", None, Some(&mut alice_pk))
        .await
        .unwrap();
    still_waits_for_the_key(&c.name, &c.client(0), &starting[0], "bob did not approve").await;
    let _ok = bob
        .orgs()
        .release_approval(&bobs, "2.0.0", None, Some(&mut bob_pk))
        .await
        .unwrap();
    let new = tokio::time::timeout(EVENTUALLY_DEADLINE, c.joined(starting))
        .await
        .expect("every approver approved: the node gets the key")[0];
    let key = |i: usize| *c.nodes[i].as_ref().unwrap().node.cluster_key();
    assert_eq!(key(new), key(0));

    let _ok = alice
        .orgs()
        .release_approval(&alices, "1.0.0", Some(false), Some(&mut alice_pk))
        .await
        .unwrap();
    let _new = tokio::time::timeout(
        EVENTUALLY_DEADLINE,
        c.join_with(|cfg| cfg.tee_release = Some("1.0.0".into())),
    )
    .await
    .expect("nodes 1 to 3 run this release and hold the key");
}

/// A person takes back an alias and a delegation of theirs through any node that may sign them in,
/// one whose release the app's organization does not approve included: neither opens the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_person_takes_back_an_alias_through_a_node_the_app_may_not_be_on() {
    let mut c = Cluster::start_dense_with(3, |cfg| cfg.tee_release = Some("1.0.0".into())).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let _home = home_org(&alice).await;
    let (app, _) = &deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let strict = alice.apps().get(app).await.map(wire).unwrap()["org"].clone();
    let strict = strict.as_str().unwrap();
    let open = alice
        .orgs()
        .create("open", None, None)
        .await
        .map(wire)
        .unwrap();
    for org in [strict, open["orgId"].as_str().unwrap()] {
        let approved = alice
            .orgs()
            .release_approval(org, "2.0.0", None, Some(&mut pk));
        let _ok = approved.await.unwrap();
    }
    let new = c
        .join_with(|cfg| cfg.tee_release = Some("2.0.0".into()))
        .await;
    let withdrawn = alice
        .orgs()
        .release_approval(strict, "2.0.0", Some(false), Some(&mut pk));
    let _ok = withdrawn.await.unwrap();
    let _ok = alice.auth().alias_set("main", app).await.unwrap();

    // That node's session alone: a client that refreshed it might be given another node's.
    let signed_in = c.client(new).sign_in(&mut pk).await.unwrap();
    let there = c.client(new);
    there.use_api_key(&signed_in.session_token).await;
    let e = there.apps().undelegate(app, "none").await.unwrap_err();
    assert_eq!(e.code(), Some("NOT_DELEGATED"), "{e}");
    let _ok = there.auth().alias_delete("main").await.unwrap();
    let e = there.apps().get(app).await.unwrap_err();
    assert_eq!(e.code(), Some("UNAUTHENTICATED"), "the app itself: {e}");
}

/// A node whose own view of the cluster is empty, as before it applies the system group, gives
/// the cluster key to no other release.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_yet_to_apply_the_system_group_gives_the_cluster_key_to_no_other_release() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it gives its nodes releases by id.
    let mut c = Cluster::start_dense_with(3, |cfg| cfg.tee_release = Some("1.0.0".into())).await;
    let (alice, _alice_pk) = signed_up(&c, 0, "alice").await;
    let _app = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let asker = (5, format!("http://127.0.0.1:{}/", free_port()));
    let joining = c
        .join_with(|cfg| {
            cfg.tee_release = Some("1.0.0".into());
            let _none = cfg.peers.insert(asker.0, asker.1.clone());
            calimero_node::testing::hold_raft(&cfg.public_url, 1, true);
        })
        .await;
    let node = &c.nodes[joining].as_ref().unwrap().node;
    assert!(node.sys(calimero_node::cluster_key::is_being_founded));

    let peers = [(4, c.urls[joining].clone()), asker].into();
    let asker = unregistered(&c.name, 5, &peers, "2.0.0");
    still_waits_for_the_key(&c.name, &c.client(joining), &asker, "nobody approved").await;
    asker.running.abort();
}

/// Before genesis there is no approver to ask, so a founder gives the cluster key to its own
/// release alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn before_genesis_the_cluster_key_goes_to_the_founders_release_alone() {
    let name = harness::cluster_name();
    let peers: BTreeMap<u64, String> = (1..=3)
        .map(|id| (id, format!("http://127.0.0.1:{}/", free_port())))
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let mut config = node_config(1, &peers, dir.path());
    config.cluster.clone_from(&name);
    config.tee_release = Some("1.0.0".into());
    let founder = run(config).await.unwrap();
    let client = client_at(&peers[&1]);

    let other = unregistered(&name, 2, &peers, "2.0.0");
    still_waits_for_the_key(&name, &client, &other, "no genesis yet").await;
    assert!(founder
        .node
        .sys(calimero_node::cluster_key::is_being_founded));

    // The founder's release takes the key; the two are a majority, so genesis follows, and with
    // no app to approve for the other release is then given it as a registered node.
    let same = unregistered(&name, 3, &peers, "1.0.0");
    for starting in [same, other] {
        let node = tokio::time::timeout(EVENTUALLY_DEADLINE, starting.running)
            .await
            .expect("the node gets the key")
            .unwrap()
            .unwrap();
        assert_eq!(node.node.cluster_key(), founder.node.cluster_key());
    }
}

/// A founder waiting for the operator's recovery leads a system group that holds nothing: fresh
/// state with no app in it approves no release.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_founder_waiting_for_its_recovery_gives_the_cluster_key_to_no_other_release() {
    let name = harness::cluster_name();
    let peers: BTreeMap<u64, String> = (1..=2)
        .map(|id| (id, format!("http://127.0.0.1:{}/", free_port())))
        .collect();
    let (dir, recovery) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut config = node_config(1, &peers, dir.path());
    config.cluster.clone_from(&name);
    config.tee_release = Some("1.0.0".into());
    config.recover_from = Some(recovery.path().to_owned());
    let founder = run(config).await.unwrap();
    harness::poll::settles(EVENTUALLY_DEADLINE, "the founder leads", true, || {
        founder.node.sys_fresh()
    })
    .await;

    let other = unregistered(&name, 2, &peers, "2.0.0");
    still_waits_for_the_key(&name, &client_at(&peers[&1]), &other, "nothing recovered").await;
    other.running.abort();
}

/// A client of the node at `url`, which attests with mock quotes.
fn client_at(url: &str) -> Client {
    Client::connect(
        url,
        Policy {
            allow_mock: true,
            ..Policy::default()
        },
    )
    .unwrap()
}

/// Node `id` started on `release` with an empty data directory, which nobody registered.
fn unregistered(name: &str, id: u64, peers: &BTreeMap<u64, String>, release: &str) -> Starting {
    let dir = tempfile::tempdir().unwrap();
    let mut config = node_config(id, peers, dir.path());
    config.cluster = name.to_owned();
    config.bootstrap = false;
    config.tee_release = Some(release.to_owned());
    Starting {
        id,
        url: peers[&id].clone(),
        dir,
        running: tokio::spawn(run(config)),
    }
}

/// `starting` holds no cluster key after asking its peers for some rounds (one a second), and
/// the node behind `asked` refuses it for its release.
async fn still_waits_for_the_key(cluster: &str, asked: &Client, starting: &Starting, why: &str) {
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert!(
        !starting
            .dir
            .path()
            .join(calimero_node::cluster_key::FILE)
            .exists(),
        "{why}, yet node {} was given the cluster key",
        starting.id
    );
    let health: Value = reqwest::get(format!("{}health", starting.url))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(health["waiting"].is_string(), "{why}: {health}");
    let request = calimero_node::cluster_key::Request {
        cluster: cluster.to_owned(),
        node: starting.id,
        token: hex::encode([1_u8; 32]),
    };
    let e = asked
        .transport()
        .json(
            Request::new(Method::POST, "internal/cluster-key")
                .json(serde_json::to_value(request).unwrap()),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("RELEASE_NOT_APPROVED"), "{why}: {e}");
}

const APPROVE_RELEASES: u32 = 1 << 10;

/// An account's id, from `/auth/me`.
async fn id_of(cl: &Client) -> String {
    cl.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Approving an organization's releases is `APPROVE_RELEASES`: the owner and
/// admins hold it, a member only when granted, refused (403, before any
/// passkey ceremony) once revoked; an outsider is told nothing (404); the
/// operator still cannot approve on a cluster whose owners decide.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn approving_an_organizations_releases_needs_approve_releases() {
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let (carol, mut carol_pk) = signed_up(&c, 2, "carol").await;
    let (dan, mut dan_pk) = signed_up(&c, 0, "dan").await;
    let org = new_org(&alice, "Docs").await;
    join((&alice, &mut alice_pk), &bob, &org, "member").await;
    join((&alice, &mut alice_pk), &carol, &org, "admin").await;
    let bob_id = id_of(&bob).await;

    let e = bob
        .orgs()
        .release_approval(&org, "9.0.0", None, Some(&mut bob_pk))
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("403"), "{e}");
    assert!(e.to_string().contains("APPROVE_RELEASES"), "{e}");

    let _ok = alice
        .orgs()
        .capabilities(
            &org,
            u64::from(APPROVE_RELEASES),
            Some(&bob_id),
            None,
            Some(&mut alice_pk),
        )
        .await
        .unwrap();
    let _ok = bob
        .orgs()
        .release_approval(&org, "9.0.0", None, Some(&mut bob_pk))
        .await
        .unwrap();
    let _ok = carol
        .orgs()
        .release_approval(&org, "9.1.0", None, Some(&mut carol_pk))
        .await
        .unwrap();
    let _ok = alice
        .orgs()
        .release_approval(&org, "9.2.0", None, Some(&mut alice_pk))
        .await
        .unwrap();
    let view = alice.orgs().get(&org, None, None).await.map(wire).unwrap();
    let approvers: Vec<String> = serde_json::from_value(view["releaseApprovers"].clone()).unwrap();
    assert!(approvers.contains(&bob_id), "{view}");
    assert_eq!(approvers.len(), 3, "{view}");
    for v in ["9.0.0", "9.1.0", "9.2.0"] {
        assert!(view["approvedReleases"]
            .as_array()
            .unwrap()
            .contains(&json!(v)));
    }

    let _ok = alice
        .orgs()
        .capabilities(&org, 0, Some(&bob_id), None, Some(&mut alice_pk))
        .await
        .map(wire)
        .unwrap();
    let e = bob
        .orgs()
        .release_approval(&org, "9.3.0", None, Some(&mut bob_pk))
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("403"), "revoked: {e}");

    let e = dan
        .orgs()
        .release_approval(&org, "9.3.0", None, Some(&mut dan_pk))
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("404"), "an outsider: {e}");

    let e = ops(&c)
        .await
        .ops()
        .release("9.4.0", None, None)
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("403"), "the operator: {e}");
}

/// Set (`Some`) or lift (`None`) 2.0.0's deadline, signed by the operator.
async fn set_deadline(c: &Cluster, after: Option<&str>) -> Result<Value, Box<Error>> {
    harness::ops_signed(
        &ops(c).await,
        "ops/releases/2.0.0/deadline",
        json!({ "after": after }),
    )
    .await
    .map_err(Box::new)
}

/// A release deadline stops new work for whoever has not approved the
/// release: before it everything goes on; after it a new app, an install and
/// an upgrade are refused `409 RELEASE_DEADLINE` naming the release, while
/// the existing app keeps answering; an account that approved it is
/// unaffected, approving lifts the stop at once, and new apps then go only
/// to nodes on the newer release. The deadlines are public.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_deadline_stops_new_work_but_not_running_apps() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it gives its nodes releases by id and asserts
    // where an app is placed.
    let c = Cluster::start_dense_with(3, |cfg| {
        cfg.tee_release = Some(if cfg.node_id == 3 { "2.0.0" } else { "1.0.0" }.into());
    })
    .await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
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
    set(&alice, &app, "v1").await.unwrap();

    // Announced for later: nothing changes yet, and anyone can read it.
    let _ok = set_deadline(&c, Some("2999-01-01T00:00:00Z"))
        .await
        .unwrap();
    let _early = alice
        .apps()
        .create(typed(json!({ "name": "early", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let public = c
        .client(1)
        .public()
        .releases_public()
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        public["deadlines"][0]["version"],
        json!("2.0.0"),
        "{public}"
    );
    assert_eq!(
        public["deadlines"][0]["after"],
        json!("2999-01-01T00:00:00Z")
    );
    let e = ops(&c)
        .await
        .ops()
        .release_deadline("2.0.0", Some("soon"), None)
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("400"), "{e}");

    // Bob approves 2.0.0 in time; then the deadline passes.
    let _ok = bob
        .orgs()
        .release_approval(&home_org(&bob).await, "2.0.0", None, Some(&mut bob_pk))
        .await
        .map(wire)
        .unwrap();
    let _ok = set_deadline(&c, Some("2001-01-01T00:00:00Z"))
        .await
        .unwrap();

    let stopped = |e: Error| {
        assert_eq!(e.code(), Some("RELEASE_DEADLINE"), "{e}");
        assert!(e.to_string().contains("2.0.0"), "{e}");
    };
    stopped(
        alice
            .apps()
            .create(typed(json!({ "name": "late", "bundle": &bundle })))
            .await
            .map(|a| a.app_id)
            .unwrap_err(),
    );
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[21; 32]);
    stopped(
        alice
            .packages()
            .upload(mpk("com.test.late", "0.1.0", &kv_wasm(), &publisher), None)
            .await
            .unwrap_err(),
    );
    let next = alice
        .packages()
        .bundle_put(variant(&kv_wasm(), "v2"))
        .await
        .map(|b| b.hash)
        .unwrap();
    stopped(
        alice
            .apps()
            .upgrade(&app, typed(json!({ "bundle": next })), None)
            .await
            .unwrap_err(),
    );
    // The running app keeps answering, reads and writes.
    set(&alice, &app, "v2").await.unwrap();
    assert_eq!(
        strong_view(&alice, &app, "get", json!({ "key": "k" })).await,
        json!("v2")
    );

    // Bob, who approved, carries on: on the newer node only.
    let bobs = bob
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let created = bob
        .apps()
        .create(typed(json!({ "name": "b", "bundle": bobs })))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(created["replicas"], json!([3]), "{created}");

    // Approving lifts it for Alice at once.
    let _ok = alice
        .orgs()
        .release_approval(&home_org(&alice).await, "2.0.0", None, Some(&mut alice_pk))
        .await
        .map(wire)
        .unwrap();
    let created = alice
        .apps()
        .create(typed(json!({ "name": "late", "bundle": bundle })))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(created["replicas"], json!([3]), "{created}");

    // Lifted by the operator: gone from the public rules.
    // Unsigned, it is not lifted; the operator's signature lifts it.
    let e = ops(&c)
        .await
        .ops()
        .release_deadline_lift("2.0.0", None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("OPERATOR_SIGNATURE_REQUIRED"), "{e}");
    let _ok = set_deadline(&c, None).await.unwrap();
    let public = c
        .client(1)
        .public()
        .releases_public()
        .await
        .map(wire)
        .unwrap();
    assert_eq!(public["deadlines"], json!([]), "{public}");
}

/// A registry install by an account that may not use a package tells it nothing of the
/// package's publisher: Acme's private package is signed by a key bound to Acme, which
/// is past a release deadline, and Bob's install of it answers as one of a package not
/// installed, never `409 RELEASE_DEADLINE`; Alice's still does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_install_names_no_stalled_publisher_of_a_package_its_installer_may_not_use() {
    // The last to start: the nodes before it found the cluster on one release.
    let c = Cluster::start_with(3, |cfg| {
        let last = cfg.node_id == cfg.peers.len() as u64;
        cfg.tee_release = Some(if last { "2.0.0" } else { "1.0.0" }.into());
    })
    .await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let acme = new_org(&alice, "Acme").await;
    let bobs = new_org(&bob, "Bobco").await;
    let key = ed25519_dalek::SigningKey::from_bytes(&[44; 32]);
    let _ok = alice
        .packages()
        .upload(mpk("com.test.secret", "1.0.0", &kv_wasm(), &key), None)
        .await
        .unwrap();
    let _ok = alice
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("orgs/{acme}/publishers"))
                .json(publisher_binding(&alice, &key, &acme).await),
            &mut alice_pk,
        )
        .await
        .unwrap();
    let _ok = bob
        .orgs()
        .release_approval(&bobs, "2.0.0", None, Some(&mut bob_pk))
        .await
        .unwrap();
    let _ok = set_deadline(&c, Some("2001-01-01T00:00:00Z"))
        .await
        .unwrap();

    let mut answers = Vec::new();
    for package in ["com.test.secret", "com.test.missing"] {
        let e = bob
            .packages()
            .install(package, "1.0.0", None)
            .await
            .unwrap_err();
        answers.push((e.code().map(str::to_owned), e.to_string()));
    }
    assert_ne!(
        answers[0].0.as_deref(),
        Some("RELEASE_DEADLINE"),
        "{answers:?}"
    );
    assert_eq!(answers[0].0, answers[1].0, "{answers:?}");
    // Acme's own member is still held to its publisher's deadline.
    let e = alice
        .packages()
        .install("com.test.secret", "1.0.0", None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("RELEASE_DEADLINE"), "{e}");
}

/// A publisher binds its package's key with the key's signature; its approvals then
/// decide which node releases hold its customers' instances. Upgrading a customer's
/// instance of a `publisher` package is the customer organization's owner's and
/// admins', its key bound or not: the publisher's
/// run moves only the instances of organizations its starter is an owner or admin
/// of, none of the customer's. A later release may give upgrades to owners, never
/// back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_publisher_package_is_upgraded_by_its_customers_owner_and_admins() {
    use calimero_bundle::UpgradeAuthority::{Owner, Publisher};
    let c = Cluster::start(3).await;
    let (pam, mut pam_pk) = signed_up(&c, 0, "pam").await;
    let (cora, mut cora_pk) = signed_up(&c, 1, "cora").await;
    let publisher = new_org(&pam, "Publisher").await;
    let customer = new_org(&cora, "Customer").await;
    let key = ed25519_dalek::SigningKey::from_bytes(&[31; 32]);
    let release = |version: &str, wasm: &[u8], upgrades| {
        mpk_full(
            "com.test.pub",
            version,
            wasm,
            &key,
            &[],
            &[],
            Some(upgrades),
        )
    };
    let kv = kv_wasm();
    let first = release("1.0.0", &kv, Publisher);
    let _ok = pam.packages().upload(first.clone(), None).await.unwrap();
    let _ok = cora.packages().upload(first, None).await.unwrap();
    let inst = cora
        .apps()
        .create(typed(
            json!({ "name": "i", "package": "com.test.pub", "org": customer }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let own = pam
        .apps()
        .create(typed(
            json!({ "name": "own", "package": "com.test.pub", "org": publisher }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();

    // The customer's owner and admins hold its upgrades; with the key unbound, the
    // instance's own organization approves its node releases.
    let a = reported_app(&cora, &format!("orgs/{customer}/apps"), &inst).await;
    assert_eq!(a["upgradesHeldBy"], json!("owner"), "{a}");
    assert_eq!(a["releasesApprovedBy"], json!("owner"), "{a}");
    assert_eq!(a["publisher"]["org"], Value::Null, "{a}");

    // Only the key's own signature over this organization's binding counts.
    let e = cora
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("orgs/{customer}/publishers"))
                .json(publisher_binding(&cora, &key, &publisher).await),
            &mut cora_pk,
        )
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("403"), "{e}");
    let binding = publisher_binding(&pam, &key, &publisher).await;
    let _ok = pam
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("orgs/{publisher}/publishers"))
                .json(binding.clone()),
            &mut pam_pk,
        )
        .await
        .unwrap();
    let view = pam
        .orgs()
        .get(&publisher, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(view["publishes"][0], binding["signerId"]);
    // Bound: the publisher's approvals now decide the customer's instance.
    let a = reported_app(&cora, &format!("orgs/{customer}/apps"), &inst).await;
    assert_eq!(a["releasesApprovedBy"], json!("publisher"), "{a}");
    assert_eq!(a["publisher"]["org"], json!(publisher), "{a}");
    let ops = c.client(2);
    ops.use_api_key("ops-secret").await;
    let a = reported_app(&ops, "ops/apps", &inst).await;
    assert_eq!(a["releasesApprovedBy"], json!("publisher"), "{a}");
    assert_eq!(a["upgradesHeldBy"], json!("owner"), "{a}");
    // The same signature again is spent.
    let e = pam
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("orgs/{publisher}/publishers")).json(binding),
            &mut pam_pk,
        )
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("403"), "{e}");

    let v2 = release("1.1.0", &variant(&kv, "v2"), Publisher);
    let _ok = pam.packages().upload(v2.clone(), None).await.unwrap();
    let _ok = cora.packages().upload(v2, None).await.unwrap();
    // The publisher's run moves its own organization's instance, never the customer's.
    let run = pam
        .orgs()
        .publisher_upgrade(
            &publisher,
            "com.test.pub",
            "1.1.0",
            None,
            None,
            Some(&mut pam_pk),
        )
        .await
        .map(wire)
        .unwrap();
    let run = finished_run(&pam, &publisher, run["runId"].as_str().unwrap()).await;
    assert_eq!(run_apps(&run, "done"), [json!(own)], "{run}");
    assert_eq!(run["items"].as_array().unwrap().len(), 1, "{run}");
    let running = cora.apps().get(&inst).await.map(wire).unwrap();
    assert_eq!(running["release"]["version"], json!("1.0.0"), "{running}");
    // The publisher may not upgrade the customer's instance by itself either: it does not
    // reach it, so it is answered as one that does not exist.
    let e = pam
        .apps()
        .upgrade(
            &inst,
            typed(json!({ "version": "1.1.0" })),
            Some(&mut pam_pk),
        )
        .await
        .unwrap_err();
    assert_eq!(e.to_string(), "404 NOT_FOUND: no such app", "{e}");
    // The customer's owner does.
    let _ok = cora
        .apps()
        .upgrade(
            &inst,
            typed(json!({ "version": "1.1.0" })),
            Some(&mut cora_pk),
        )
        .await
        .unwrap();

    // Upgrades go to owners in a later release, never back.
    let _ok = pam
        .packages()
        .upload(release("1.2.0", &variant(&kv, "v3"), Owner), None)
        .await
        .map(wire)
        .unwrap();
    let e = pam
        .packages()
        .upload(release("1.3.0", &variant(&kv, "v4"), Publisher), None)
        .await
        .unwrap_err();
    assert!(e.to_string().starts_with("409"), "{e}");
}

/// A publisher's run judges each instance's target by the instance's owner: Pam, an admin
/// of Cora's organization, installs 1.1.0 private to her own, and her run does not move Cora's
/// instance onto a release Cora may not use.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_publisher_run_never_moves_another_orgs_app_onto_a_release_it_may_not_use() {
    use calimero_bundle::UpgradeAuthority::Publisher;
    let c = Cluster::start(3).await;
    let (pam, mut pam_pk) = signed_up(&c, 0, "pam").await;
    let (cora, mut cora_pk) = signed_up(&c, 1, "cora").await;
    let publisher = new_org(&pam, "Publisher").await;
    let customer = new_org(&cora, "Customer").await;
    join((&cora, &mut cora_pk), &pam, &customer, "admin").await;
    let key = ed25519_dalek::SigningKey::from_bytes(&[32; 32]);
    let release = |version: &str, wasm: &[u8]| {
        mpk_full(
            "com.test.pub",
            version,
            wasm,
            &key,
            &[],
            &[],
            Some(Publisher),
        )
    };
    let kv = kv_wasm();
    let _ok = pam
        .packages()
        .upload(release("1.0.0", &kv), Some(&publisher))
        .await
        .unwrap();
    let _ok = cora
        .packages()
        .upload(release("1.0.0", &kv), Some(&customer))
        .await
        .unwrap();
    let inst = cora
        .apps()
        .create(typed(
            json!({ "name": "i", "package": "com.test.pub", "org": customer }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let _ok = pam
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("orgs/{publisher}/publishers"))
                .json(publisher_binding(&pam, &key, &publisher).await),
            &mut pam_pk,
        )
        .await
        .unwrap();
    let _ok = pam
        .packages()
        .upload(release("1.1.0", &variant(&kv, "v2")), Some(&publisher))
        .await
        .unwrap();

    let run = pam
        .orgs()
        .publisher_upgrade(
            &publisher,
            "com.test.pub",
            "1.1.0",
            None,
            None,
            Some(&mut pam_pk),
        )
        .await
        .map(wire)
        .unwrap();
    let run = finished_run(&pam, &publisher, run["runId"].as_str().unwrap()).await;
    assert!(run_apps(&run, "done").is_empty(), "{run}");
    assert!(run_apps(&run, "failed").contains(&json!(inst)), "{run}");
    let running = cora.apps().get(&inst).await.map(wire).unwrap();
    assert_eq!(running["release"]["version"], json!("1.0.0"), "{running}");
}
