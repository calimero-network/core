//! The operator's API: the ops token, quotas, status, groups and inspecting a
//! stopped node's store.

use super::*;

/// A quota post changes the limits it names and keeps the others; a key that
/// names no limit is refused instead of ignored (mdma reset `maxAccounts` on
/// every save by posting the four it knew).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_quota_post_changes_only_what_it_names() {
    let c = Cluster::start(3).await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let _ok = ops
        .ops()
        .quotas_set(
            typed(json!({ "maxAccounts": 7 })),
            Some(&harness::operator_sign),
        )
        .await
        .unwrap();
    let _ok = ops
        .ops()
        .quotas_set(
            typed(json!({ "maxOrgsPerAccount": 3 })),
            Some(&harness::operator_sign),
        )
        .await
        .unwrap();
    let q = ops.ops().quotas_get().await.map(wire).unwrap();
    assert_eq!(q["maxAccounts"], json!(7), "{q}");
    assert_eq!(q["maxOrgsPerAccount"], json!(3), "{q}");
    let e = ops
        .transport()
        .approved(
            Request::new(Method::POST, "ops/quotas").json(json!({ "maxAcounts": 1 })),
            None,
            Some(&harness::operator_sign),
        )
        .await
        .unwrap_err();
    assert!(e.to_string().contains("maxAcounts"), "{e}");
    assert_eq!(ops.ops().quotas_get().await.map(wire).unwrap(), q);
}

/// How many of `n` organizations `who` makes before one is refused `QUOTA_EXCEEDED`.
async fn orgs_made(who: &Client, n: usize) -> usize {
    for i in 0..n {
        if let Err(e) = who.orgs().create(&format!("Org {i}"), None, None).await {
            assert_eq!(e.code(), Some("QUOTA_EXCEEDED"), "{e}");
            return i;
        }
    }
    n
}

/// The operator raises one account's bound on the organizations it owns with `POST
/// /ops/quotas { account, maxOrgs }`: that account makes more than the cluster's bound, another
/// does not, `GET /ops/quotas` lists it under `accounts`, a limit that is not an account's is
/// refused, and cleared the account keeps what it made.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_accounts_own_bound_on_its_organizations() {
    let c = Cluster::start(3).await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let (alice, _alice_pk) = signed_up(&c, 1, "alice").await;
    let (bob, _bob_pk) = signed_up(&c, 2, "bob").await;
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let set = |body: Value| harness::ops_signed(&ops, "ops/quotas", body);
    let _ok = set(json!({ "maxOrgsPerAccount": 2 })).await.unwrap();
    // Once the cluster version that brings it is logged.
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        match set(json!({ "account": alice_id, "maxOrgs": 4 })).await {
            Ok(_) => break,
            Err(e) if e.code() == Some("FEATURE_NOT_ACTIVE") => {
                assert!(std::time::Instant::now() < deadline, "{e}");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Err(e) => panic!("{e}"),
        }
    }
    let q = ops.ops().quotas_get().await.map(wire).unwrap();
    assert_eq!(q["accounts"][&alice_id], json!({ "maxOrgs": 4 }), "{q}");
    assert_eq!(q["maxOrgsPerAccount"], json!(2), "{q}");
    let e = set(json!({ "account": alice_id, "maxFileBytes": 1 }))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("UNKNOWN_QUOTA"), "{e}");

    assert_eq!(orgs_made(&alice, 6).await, 4);
    assert_eq!(orgs_made(&bob, 6).await, 2);

    // Cleared: alice keeps her four, and makes none past the cluster's two.
    let _ok = set(json!({ "account": alice_id, "maxOrgs": null }))
        .await
        .unwrap();
    let q = ops.ops().quotas_get().await.map(wire).unwrap();
    assert!(q.get("accounts").is_none(), "{q}");
    let owned = alice.auth().me().await.map(wire).unwrap()["orgs"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(owned, 4);
    assert_eq!(orgs_made(&alice, 1).await, 0);
}

/// `--ops-token-sha256`: the node holds only the token's hash, and the token
/// (not the hash) opens the Ops API; and its Prometheus metrics.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_ops_token_can_be_given_as_a_hash_and_metrics_count() {
    use sha2::Digest;
    let hash = hex::encode(sha2::Sha256::digest(b"hashed-secret"));
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it counts the system voters of a three-node
    // cluster.
    let c = Cluster::start_dense_with(3, |cfg| {
        cfg.ops_token = None;
        cfg.ops_token_sha256 = Some(hash.clone());
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (_app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let ops = c.client(0);
    ops.use_api_key("hashed-secret").await;
    assert!(ops.ops().status(None, None).await.is_ok());
    let wrong = c.client(0);
    wrong.use_api_key(&hash).await;
    assert!(
        wrong.ops().status(None, None).await.is_err(),
        "the hash is not the credential"
    );
    wrong.use_api_key("ops-secret").await;
    assert!(wrong.ops().status(None, None).await.is_err());

    let metrics = ops.ops().metrics().await.unwrap();
    assert!(metrics.contains("calimero_apps 1"), "{metrics}");
    assert!(metrics.contains("calimero_accounts 1"), "{metrics}");
    assert!(metrics.contains("calimero_system_voters 3"), "{metrics}");
    assert!(
        metrics.contains("# TYPE calimero_hosted_groups gauge"),
        "{metrics}"
    );
    assert!(alice.ops().metrics().await.is_err(), "operators only");
}

/// An empty ops token, or the hash of one, is never a credential: a request
/// with no `Authorization` header would carry exactly that.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_empty_ops_token_opens_nothing() {
    use sha2::Digest;
    let empty_hash = hex::encode(sha2::Sha256::digest(b""));
    for (token, hash) in [(Some(String::new()), None), (None, Some(empty_hash))] {
        let c = Cluster::start_with(3, |cfg| {
            cfg.ops_token = token.clone();
            cfg.ops_token_sha256 = hash.clone();
        })
        .await;
        let anyone = c.client(0);
        let e = anyone.ops().status(None, None).await.unwrap_err();
        assert!(e.to_string().starts_with("403"), "{e}");
        anyone.use_api_key("").await;
        let e = anyone.ops().status(None, None).await.unwrap_err();
        assert!(e.to_string().starts_with("403"), "{e}");
    }
}

/// `/ops/status` says whether outbound HTTPS is on, so an operator sees a node
/// started without `[outbound]`; it counts the allowed hosts and never names them or a secret.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ops_status_reports_outbound_as_counts() {
    let on = |hosts: &[&str]| {
        let settings = calimero_outbound::OutboundSettings {
            enabled: true,
            hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
            ..calimero_outbound::OutboundSettings::default()
        };
        calimero_outbound::OutboundService::from_settings(&settings).unwrap()
    };
    for (service, want) in [
        (
            None,
            json!({ "enabled": false, "anyHost": false, "hosts": 0 }),
        ),
        (
            on(&["*"]),
            json!({ "enabled": true, "anyHost": true, "hosts": 0 }),
        ),
        (
            on(&["api.example.com", "hooks.example.org"]),
            json!({ "enabled": true, "anyHost": false, "hosts": 2 }),
        ),
    ] {
        let c = Cluster::start_with(1, |cfg| cfg.outbound.clone_from(&service)).await;
        let ops = c.client(0);
        ops.use_api_key("ops-secret").await;
        let status = ops.ops().status(None, None).await.map(wire).unwrap();
        assert_eq!(status["outbound"], want);
    }
}

/// `GET /ops/groups` lists the control-plane groups a node hosts: root, the organization's
/// tenant group (keyed by the organization) and the four session groups, each with this node's
/// role, its leader and members (none yet while it hosts a group it has not joined); across
/// the three nodes each group has exactly one leader,
/// and its pages, read `limit` at a time, add up to the whole list.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn each_node_lists_its_control_plane_groups_for_the_operator() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it expects every node to list the tenant group,
    // which only its holders do.
    let c = Cluster::start_dense(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("Grouped", None, None)
        .await
        .unwrap()
        .org_id;
    let mut ops_on = Vec::new();
    for i in 0..3 {
        let cl = c.client(i);
        cl.use_api_key("ops-secret").await;
        ops_on.push(cl);
    }
    // Every node hosts the new organization's tenant group once it formed, and has joined
    // every group it hosts.
    let listed = harness::poll::eventually(
        harness::poll::EVENTUALLY,
        "every node lists the tenant group with a leader",
        || async {
            let mut all = Vec::new();
            for cl in &ops_on {
                let page = cl.ops().groups(None, None).await.map(wire).unwrap();
                all.push(page);
            }
            let led = all
                .iter()
                .flat_map(|p| p["items"].as_array().unwrap().clone())
                .filter(|g| g["family"] == json!("tenant") && g["key"] == json!(org))
                .filter(|g| g["role"] == json!("leader"))
                .count();
            // A node hosts a group before it joins it (no members yet, `role: none`).
            let joined = all
                .iter()
                .flat_map(|p| p["items"].as_array().unwrap().clone())
                .all(|g| !g["voters"].as_array().unwrap().is_empty());
            // And a node that has not formed the tenant group yet lists none of it: wait until
            // every node lists it, not only the one that leads it.
            let hosted = all
                .iter()
                .filter(|p| {
                    p["items"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|g| g["family"] == json!("tenant") && g["key"] == json!(org))
                })
                .count();
            if led == 1 && joined && hosted == all.len() {
                Ok(all)
            } else {
                Err(format!(
                    "{led} leaders of the tenant group, {hosted} of {} nodes list it, all joined: {joined}",
                    all.len()
                ))
            }
        },
    )
    .await;
    let mut leaders: BTreeMap<u64, usize> = BTreeMap::new();
    for page in &listed {
        assert_eq!(page["next"], Value::Null, "{page}");
        let groups = page["items"].as_array().unwrap();
        let of = |family: &str| {
            groups
                .iter()
                .filter(|g| g["family"] == json!(family))
                .count()
        };
        assert_eq!(of("root"), 1, "{page}");
        assert_eq!(of("session"), 4, "{page}");
        assert!(
            groups
                .iter()
                .any(|g| g["family"] == json!("tenant") && g["key"] == json!(org)),
            "{page}"
        );
        let ids: Vec<u64> = groups
            .iter()
            .map(|g| g["group"].as_u64().unwrap())
            .collect();
        assert!(ids.windows(2).all(|w| w[0] < w[1]), "by group id: {ids:?}");
        for g in groups {
            assert!(!g["voters"].as_array().unwrap().is_empty(), "{g}");
            assert!(g["applied"].as_u64().unwrap() <= g["lastLog"].as_u64().unwrap_or(0) + 1);
            if g["role"] == json!("leader") {
                *leaders.entry(g["group"].as_u64().unwrap()).or_default() += 1;
            }
        }
    }
    assert!(
        leaders.values().all(|n| *n == 1),
        "one leader per group: {leaders:?}"
    );
    assert_eq!(
        leaders.len(),
        6,
        "root, the tenant and four session groups: {leaders:?}"
    );

    // Paged two at a time, node 0's list is the same groups in the same order.
    let whole: Vec<u64> = listed[0]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["group"].as_u64().unwrap())
        .collect();
    let mut paged = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let page = ops_on[0]
            .ops()
            .groups(after.as_deref(), Some(2))
            .await
            .map(wire)
            .unwrap();
        paged.extend(
            page["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|g| g["group"].as_u64().unwrap()),
        );
        match page["next"].as_str() {
            Some(n) => after = Some(n.to_owned()),
            None => break,
        }
    }
    assert_eq!(paged, whole);
    let err = ops_on[0]
        .ops()
        .groups(Some("not-a-group"), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("BAD_CURSOR"), "{err}");
    // An account is not the operator.
    assert!(alice.ops().groups(None, None).await.is_err());
}

/// `merod inspect`: a stopped node's data directory, read
/// offline. The raw layout without the key; with it, each group's metadata.
/// It also guards `Running::stop` waiting until the store is closed: a task
/// still running held the RocksDB lock that `inspect` needs (about 1 run in 32
/// failed under load).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stopped_nodes_store_can_be_inspected() {
    let mut c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let _ = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    c.stop(1).await;
    let dir = c._dirs[1].path().to_owned();
    let raw = calimero_node::inspect::inspect(&dir, None).unwrap();
    let groups = raw["groups"].as_object().unwrap();
    assert!(groups.contains_key("1"), "the system group: {raw}");
    assert!(groups.len() >= 2, "the app's group too: {raw}");
    assert!(raw["blobs"].as_u64().unwrap() >= 1, "the bundle: {raw}");
    assert!(groups["1"]["logEntries"].as_u64().unwrap() > 0);
    let opened = calimero_node::inspect::inspect(&dir, Some([42u8; 32])).unwrap();
    assert!(
        opened["groups"]["1"]["values"]
            .as_object()
            .is_some_and(|v| !v.is_empty()),
        "{opened}"
    );
}
