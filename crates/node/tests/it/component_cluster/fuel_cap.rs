//! Fuel caps and quotas: an account's, an organization's and a developer's daily
//! fuel, and quota settings that wait for every node to run this release.

use calimero_node::node::CallRequest;

use super::joining::{account, at_once, create, shared_node, Held, Moving};
use super::*;

/// A developer at its daily fuel quota gets `429 QUOTA_EXCEEDED` on a call to
/// any of its apps, before the call runs (here the owner's personal organization,
/// where her instances go); its apps' timers still tick and `init` still runs,
/// and both still count.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_account_over_its_daily_fuel_gets_429_and_its_timers_still_tick() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;
    // One unit of fuel: the app's own `init` uses it up.
    set_fuel_limit(&ops, 1).await;
    fuel_limit_everywhere(&c, 1).await;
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

    let err = alice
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
        .unwrap_err();
    assert_eq!(err.code(), Some("QUOTA_EXCEEDED"), "{err}");
    assert!(
        matches!(err, calimero_client::Error::Api { status: 429, .. }),
        "{err}"
    );
    let me = alice.auth().usage().await.map(wire).unwrap();
    let dev = developer_usage(&alice, &app).await;
    let before = figure(&dev["developerFuelToday"]);
    assert!(before >= 1, "{dev}");
    // Only `init` ran: it is the whole of the account's day, and the app's.
    let u = app_usage(&alice, &app).await;
    assert_eq!(figure(&u["today"]["runs"]), 1, "{u}");
    assert_eq!(figure(&u["today"]["fuel"]), before, "{u} vs {dev}");
    let _writes = figure(&dev["developerWritesToday"]);
    let _bytes = figure(&me["bundleBytes"]);
    assert_eq!(me["quotas"]["maxFuelPerDeveloperPerDay"], json!("1"));
    assert!(
        alice
            .apps()
            .view(
                &app,
                "get",
                Some(json!({ "key": "k" })),
                Some(ViewsRequestConsistency::Strong),
                None
            )
            .await
            .unwrap()
            .result
            .is_null(),
        "the refused call ran"
    );

    // Its timer ticks anyway, and the tick counts.
    c.advance_all(HOUR);
    let _rows = beats_reach(&alice, &app, 1, 10).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let u = app_usage(&alice, &app).await;
        if usage_totals(&u).0 >= 2 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the tick never counted: {u}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let after = figure(&developer_usage(&alice, &app).await["developerFuelToday"]);
    assert!(
        after > before,
        "the tick's fuel did not count: {before} → {after}"
    );

    // A second app's `init` runs while over the quota; its calls are refused too.
    let second = alice
        .apps()
        .create(typed(json!({ "name": "kv2", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let u = app_usage(&alice, &second).await;
    assert_eq!(figure(&u["today"]["runs"]), 1, "{u}");
    let err = alice
        .apps()
        .call(
            &second,
            "set",
            Some(json!({ "key": "k", "value": "v" })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("QUOTA_EXCEEDED"), "{err}");
}

/// A limit of 0 (the default) never refuses; a refusal is not logged, so the
/// same idempotency key runs once the limit is lifted.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fuel_limit_of_zero_never_refuses() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;
    let quotas = ops.ops().quotas_get().await.map(wire).unwrap();
    assert_eq!(quotas["maxFuelPerDeveloperPerDay"], json!("0"), "{quotas}");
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
    for i in 0..20 {
        let _r = alice
            .apps()
            .call(
                &app,
                "set",
                Some(json!({ "key": format!("k{i}"), "value": "v" })),
                None,
                None,
                None,
            )
            .await
            .unwrap();
    }
    let used = figure(&developer_usage(&alice, &app).await["developerFuelToday"]);
    assert!(used > 0);

    set_fuel_limit(&ops, used).await;
    fuel_limit_everywhere(&c, used).await;
    let err = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "late", "value": "v" })),
            Some("late-key"),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("QUOTA_EXCEEDED"), "{err}");

    set_fuel_limit(&ops, 0).await;
    fuel_limit_everywhere(&c, 0).await;
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "late", "value": "v" })),
            Some("late-key"),
            None,
            None,
        )
        .await
        .unwrap();
    let got = alice
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "late" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap()
        .result;
    assert_eq!(got, json!("v"), "the key the refusal did not spend ran");
}

/// The daily fuel cap holds per developer. An org app made from a release has
/// the org as its developer: over the cap it gets 429, while its owner's apps in her
/// personal organization, another developer under the cap, still run.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_org_over_its_fuel_cap_gets_429_while_its_owners_personal_apps_run() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;
    let acme = new_org(&alice, "Acme").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let personal = alice
        .apps()
        .create(typed(
            json!({ "name": "kv", "bundle": &bundle, "newOrg": { "name": "Mine" } }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let in_org = alice
        .apps()
        .create(typed(
            json!({ "name": "kv-org", "bundle": &bundle, "org": acme }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    // The org burns far more than the owner's own app (its own organization) will.
    let home = alice.apps().get(&personal).await.map(wire).unwrap()["org"]
        .as_str()
        .unwrap()
        .to_owned();
    let mine = figure(&alice.orgs().usage(&home).await.map(wire).unwrap()["developerFuelToday"]);
    let mut org_fuel = 0;
    for i in 0..400 {
        set(&alice, &in_org, &format!("v{i}")).await.unwrap();
        org_fuel =
            figure(&alice.orgs().usage(&acme).await.map(wire).unwrap()["developerFuelToday"]);
        if org_fuel > 20 * mine.max(1) {
            break;
        }
    }
    assert!(
        org_fuel > 20 * mine.max(1),
        "org {org_fuel}, personal {mine}"
    );
    set_fuel_limit(&ops, org_fuel).await;
    fuel_limit_everywhere(&c, org_fuel).await;

    let err = alice
        .apps()
        .call(
            &in_org,
            "set",
            Some(json!({ "key": "k", "value": "x" })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("QUOTA_EXCEEDED"), "{err}");
    alice
        .apps()
        .call(
            &personal,
            "set",
            Some(json!({ "key": "k", "value": "x" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
}

/// Two apps of `cl`'s account on different nodes of a cluster that keeps one replica per
/// app: `(app, its node's index)` for each.
async fn apps_apart(c: &Cluster, cl: &Client, bundle: &str) -> ((String, usize), (String, usize)) {
    let node = &c.nodes[0].as_ref().unwrap().node;
    let mut placed: Vec<(String, usize)> = Vec::new();
    for i in 0..8 {
        let app = cl
            .apps()
            .create(typed(
                json!({ "name": &format!("kv{i}"), "bundle": bundle }),
            ))
            .await
            .map(|a| a.app_id)
            .unwrap();
        let at = node
            .sys_until(|s| s.apps.records.get(&app).map(|a| a.replicas.clone()))
            .await
            .unwrap();
        let idx = usize::try_from(at[0]).unwrap() - 1;
        if let Some(first) = placed.iter().find(|(_, n)| *n != idx) {
            return (first.clone(), (app, idx));
        }
        placed.push((app, idx));
    }
    panic!("every app landed on one node: {placed:?}");
}

/// An app's replica that is still getting its copy does not count as an app that used nothing:
/// its developer's cap holds on that node as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_fuel_cap_counts_an_app_whose_copy_here_is_still_empty() {
    let c = Cluster::start_with(3, |cfg| cfg.replicas = 1).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = (alice.packages().bundle_put(kv_wasm()).await).unwrap().hash;
    let ((a, ia), (b, _ib)) = apps_apart(&c, &alice, &bundle).await;
    for i in 0..20 {
        set(&alice, &b, &format!("v{i}")).await.unwrap();
    }
    let b_fuel = figure(&app_usage(&alice, &b).await["today"]["fuel"]);
    let ops = c.client(ia);
    ops.use_api_key("ops-secret").await;
    set_fuel_limit(&ops, b_fuel).await;
    fuel_limit_everywhere(&c, b_fuel).await;
    let onto = |_: &[u64], _| vec![1, 2, 3];
    let m = Moving::of(c, vec![], b, Held::Messages, onto).await;
    let asked = &m.c.nodes[ia].as_ref().unwrap().node;
    asked.refresh_usage().await;
    let e = set(&alice, &a, "v").await.unwrap_err();
    assert_eq!(e.code(), Some("QUOTA_EXCEEDED"), "{e}");
}

/// The cap of an app's developer does not wait for a replica of another of their apps that takes a
/// newer copy over: it counts what the other replicas last said that app used, though they
/// install one too since.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_fuel_cap_waits_for_no_install() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let a = create(&alice, json!({})).await;
    let b = create(&alice, json!({})).await;
    for i in 0..20 {
        set(&alice, &b, &format!("v{i}")).await.unwrap();
    }
    let b_fuel = figure(&app_usage(&alice, &b).await["today"]["fuel"]);
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    set_fuel_limit(&ops, b_fuel).await;
    fuel_limit_everywhere(&c, b_fuel).await;
    let leader = c.app_leader(&a).unwrap();
    let asked = shared_node(&c, leader);
    asked.refresh_usage().await;
    let caller = account(&alice).await;
    let args = json!({ "key": "k", "value": "v" });
    let call = CallRequest::new(a, "set".into(), args, caller);
    let mut replicas = Vec::new();
    for i in 0..3 {
        replicas.push(hosted_on(&c, i, &b).await);
    }
    let _installing: Vec<_> = replicas.iter().map(|g| g.hold_state()).collect();
    let n = Arc::clone(&asked);
    at_once("the usage", async move { n.refresh_usage().await }).await;
    let refused = at_once("the call", async move { asked.call_component(&call).await });
    let e = refused.await.unwrap_err();
    assert_eq!(e.code, "QUOTA_EXCEEDED", "{}", e.message);
}

/// A call whose cap waits for the apply of another app of the developer does not hold up what the
/// node learns of its peers' usage meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cap_that_waits_for_an_apply_holds_up_no_other() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let a = create(&alice, json!({})).await;
    let b = create(&alice, json!({})).await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let cap = 1_000_000_000_000;
    set_fuel_limit(&ops, cap).await;
    fuel_limit_everywhere(&c, cap).await;
    let leader = c.app_leader(&a).unwrap();
    let node = shared_node(&c, leader);
    let args = json!({ "key": "k", "value": "v" });
    let call = CallRequest::new(a, "set".into(), args, account(&alice).await);
    let other = hosted_on(&c, leader, &b).await;
    let n = Arc::clone(&node);
    let called = {
        let _applying = other.hold_apply();
        let called = tokio::spawn(async move { n.call_component(&call).await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!called.is_finished(), "the cap did not read the other app");
        at_once("the usage", async move { node.refresh_usage().await }).await;
        called
    };
    let ran = called.await.unwrap().unwrap();
    assert_eq!(ran.status, calimero_node::app::Status::Ok);
}

/// Stops node `i` and leaves its port accepting connections that never answer: a
/// peer that hangs rather than refuses.
async fn hang(c: &mut Cluster, i: usize) {
    let addr = c.configs[i].listen;
    c.stop(i).await;
    let listener = std::net::TcpListener::bind(addr).unwrap();
    drop(std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming().flatten() {
            held.push(stream);
        }
    }));
}

/// The cap never asks a peer during a call, so a replica of another
/// of the developer's apps that hangs adds nothing to the call.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_fuel_cap_asks_no_peer_during_a_call_while_a_replica_hangs() {
    let mut c = Cluster::start_with(3, |cfg| cfg.replicas = 1).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let ((a, ia), (_b, ib)) = apps_apart(&c, &alice, &bundle).await;
    let ops = c.client(ia);
    ops.use_api_key("ops-secret").await;
    set_fuel_limit(&ops, 1_000_000_000_000_000).await;
    fuel_limit_everywhere(&c, 1_000_000_000_000_000).await;

    hang(&mut c, ib).await;
    let cl = c.client(ia);
    let _s = cl.sign_in(&mut pk).await.unwrap();
    warm(&cl, &a).await;
    let started = std::time::Instant::now();
    cl.apps()
        .call(
            &a,
            "set",
            Some(json!({ "key": "k", "value": "v" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let took = started.elapsed();
    assert!(
        took < Duration::from_secs(2),
        "the call waited on the hung replica: {took:?}"
    );
}

/// A developer over its cap is refused within one refresh, and a peer
/// that stops answering keeps the figure it last reported, so the cap does not fail
/// open the moment one replica is down.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_over_cap_developer_is_refused_within_one_refresh_while_a_peer_hangs() {
    let mut c = Cluster::start_with(3, |cfg| cfg.replicas = 1).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let ((a, ia), (b, ib)) = apps_apart(&c, &alice, &bundle).await;
    let ops = c.client(ia);
    ops.use_api_key("ops-secret").await;
    set_fuel_limit(&ops, 1_000_000_000_000_000).await;
    fuel_limit_everywhere(&c, 1_000_000_000_000_000).await;

    // B burns well past what A's `init` took.
    for i in 0..20 {
        set(&alice, &b, &format!("v{i}")).await.unwrap();
    }
    let b_fuel = figure(&app_usage(&alice, &b).await["today"]["fuel"]);
    let a_fuel = figure(&app_usage(&alice, &a).await["today"]["fuel"]);
    assert!(a_fuel < b_fuel, "a {a_fuel}, b {b_fuel}");
    set_fuel_limit(&ops, b_fuel).await;
    fuel_limit_everywhere(&c, b_fuel).await;
    // One refresh carries B's figure to A's node.
    tokio::time::sleep(calimero_node::node::USAGE_REFRESH + Duration::from_secs(1)).await;

    hang(&mut c, ib).await;
    let cl = c.client(ia);
    let _s = cl.sign_in(&mut pk).await.unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let err = loop {
        match cl
            .apps()
            .call(
                &a,
                "set",
                Some(json!({ "key": "k", "value": "v" })),
                None,
                None,
                None,
            )
            .await
        {
            Err(e) if e.code() == Some("QUOTA_EXCEEDED") => break e,
            other => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "never refused while B's node hangs: {other:?}"
                );
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
    };
    assert!(
        matches!(err, calimero_client::Error::Api { status: 429, .. }),
        "{err}"
    );
}

/// An xcall delivered into an app whose developer is over its fuel
/// cap is refused like a client's call (`429 QUOTA_EXCEEDED`), and does not run.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_delivered_xcall_into_an_over_cap_developers_app_is_refused() {
    use calimero_node::component::xcall::XcallFrom;
    use calimero_node::node::CallRequest;
    use calimero_node::types::Caller;

    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let source = alice
        .apps()
        .create(typed(json!({ "name": "from", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let target = alice
        .apps()
        .create(typed(json!({ "name": "to", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    // The two apps' `init` runs use more than the one unit allowed below.
    set_fuel_limit(&ops, 1).await;
    fuel_limit_everywhere(&c, 1).await;

    let node = &c.nodes[0].as_ref().unwrap().node;
    let req = CallRequest {
        idempotency_key: Some(format!("node:xcall-{source}-1")),
        xcall: Some(XcallFrom {
            source: source.clone(),
            seq: 1,
            budget: None,
        }),
        ..CallRequest::new(
            target.clone(),
            // `allow(app = "*")`: the target would take it from the source.
            "setFromApp".into(),
            json!({ "key": "k", "value": "x" }),
            Caller::App {
                app: source.clone(),
            },
        )
    };
    let err = node.call_component(&req).await.expect_err("the xcall ran");
    assert_eq!(err.code, "QUOTA_EXCEEDED", "{err:?}");
    assert_eq!(err.status, 429);
    let got = alice
        .apps()
        .view(
            &target,
            "get",
            Some(json!({ "key": "k" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap()
        .result;
    assert!(got.is_null(), "the refused xcall wrote: {got}");
}

/// The fuel cap is a decimal string in JSON, kept exact past 2^53; a number is
/// refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_fuel_cap_is_a_decimal_string() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;
    let big = "9007199254740993"; // 2^53 + 1
    let _ok = ops
        .ops()
        .quotas_set(
            typed(json!({ "maxFuelPerDeveloperPerDay": big })),
            Some(&common::operator_sign),
        )
        .await
        .map(wire)
        .unwrap();
    // `ops/quotas` and `/auth/usage` read the replica of the node they reach: wait
    // until every node applied the write.
    fuel_limit_everywhere(&c, 9_007_199_254_740_993).await;
    let quotas = ops.ops().quotas_get().await.map(wire).unwrap();
    assert_eq!(quotas["maxFuelPerDeveloperPerDay"], json!(big), "{quotas}");
    let me = alice.auth().usage().await.map(wire).unwrap();
    assert_eq!(
        me["quotas"]["maxFuelPerDeveloperPerDay"],
        json!(big),
        "{me}"
    );

    // A number, not the decimal string the route takes: sent raw, as the
    // request type cannot carry it.
    let err = ops
        .transport()
        .json(
            Request::new(Method::POST, "ops/quotas")
                .json(json!({ "maxFuelPerDeveloperPerDay": 5 })),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(err, calimero_client::Error::Api { status: 400, .. }),
        "{err}"
    );
    for bad in ["", "-1", "01", "1e3"] {
        let err = ops
            .ops()
            .quotas_set(typed(json!({ "maxFuelPerDeveloperPerDay": bad })), None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, calimero_client::Error::Api { status: 400, .. }),
            "{bad:?}: {err}"
        );
    }
}

/// A fuel cap is written only once every node runs this release or newer, as an app's
/// `base_seq` waits on its replicas' releases; an older node would drop it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fuel_cap_waits_until_every_node_runs_this_release() {
    let mut c = Cluster::start_with(3, |cfg| {
        cfg.release = if cfg.node_id == 3 { "0.9.0" } else { "1.0.0" }.into();
    })
    .await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let err = ops
        .ops()
        .quotas_set(typed(json!({ "maxFuelPerDeveloperPerDay": "1000" })), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("UPGRADE_PENDING"), "{err}");
    assert!(
        matches!(err, calimero_client::Error::Api { status: 409, .. }),
        "{err}"
    );
    let behind = &err.details().unwrap()["nodes"];
    assert_eq!(
        behind,
        &json!([{ "node": 3, "release": "0.9.0" }]),
        "{err:?}"
    );
    // Other quotas, and a cap of 0, are written as before.
    let _ok = ops
        .ops()
        .quotas_set(
            typed(json!({ "maxAppsPerAccount": 7 })),
            Some(&common::operator_sign),
        )
        .await
        .map(wire)
        .unwrap();
    let quotas = ops.ops().quotas_get().await.map(wire).unwrap();
    assert_eq!(quotas["maxFuelPerDeveloperPerDay"], json!("0"));

    // Node 3 runs the release now: the cap is written.
    c.restart(2, |cfg| cfg.release = "1.0.0".into()).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match ops
            .ops()
            .quotas_set(
                typed(json!({ "maxFuelPerDeveloperPerDay": "1000" })),
                Some(&common::operator_sign),
            )
            .await
            .map(wire)
        {
            Ok(_) => break,
            Err(e) => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "still refused after the upgrade: {e}"
                );
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }
    fuel_limit_everywhere(&c, 1000).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn org_quotas_wait_for_the_release_then_merge_and_clear() {
    let mut c = Cluster::start_with(3, |cfg| {
        cfg.release = if cfg.node_id == 3 { "0.9.0" } else { "1.0.0" }.into();
    })
    .await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let err = ops
        .ops()
        .quotas_set(typed(json!({ "org": "x", "maxConcurrentRuns": 1 })), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("UPGRADE_PENDING"), "{err}");
    c.restart(2, |cfg| cfg.release = "1.0.0".into()).await;
    let set = |body: serde_json::Value| {
        let ops = &ops;
        async move {
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            loop {
                match ops
                    .transport()
                    .approved(
                        Request::new(Method::POST, "ops/quotas").json(body.clone()),
                        None,
                        Some(&common::operator_sign),
                    )
                    .await
                {
                    Ok(_) => return,
                    Err(e) => {
                        assert!(std::time::Instant::now() < deadline, "still refused: {e}");
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                }
            }
        }
    };
    set(json!({ "org": "x", "maxConcurrentRuns": 1 })).await;
    set(json!({ "org": "x", "computeFuel": "99" })).await;
    let shown = ops.ops().quotas_get().await.map(wire).unwrap();
    assert_eq!(
        shown["orgs"],
        json!({ "x": { "maxConcurrentRuns": 1, "computeFuel": "99" } })
    );
    set(json!({ "org": "x", "maxConcurrentRuns": null, "computeFuel": null })).await;
    assert_eq!(
        ops.ops().quotas_get().await.map(wire).unwrap()["orgs"],
        json!({})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn pools_wait_until_every_node_runs_this_release() {
    let mut c = Cluster::start_with(3, |cfg| {
        cfg.release = if cfg.node_id == 3 { "0.9.0" } else { "1.0.0" }.into();
    })
    .await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    // A pool names the job nodes it is for: a replica given one is refused before anything
    // is signed, so no older node is asked to read a field it drops.
    let err = ops
        .ops()
        .register_node(9, "http://127.0.0.1:1", None, Some("standard"), None, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("POOL_FOR_JOB_NODES"), "{err}");
    let pools = json!({ "pools": { "standard": { "runsPerNode": 2, "maxMemoryMib": 4096 } } });
    let err = ops
        .ops()
        .pools_set(typed(pools["pools"].clone()), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("UPGRADE_PENDING"), "{err}");
    assert!(
        matches!(err, calimero_client::Error::Api { status: 409, .. }),
        "{err}"
    );
    c.restart(2, |cfg| cfg.release = "1.0.0".into()).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match ops
            .ops()
            .pools_set(typed(pools["pools"].clone()), Some(&common::operator_sign))
            .await
        {
            Ok(_) => break,
            Err(e) => {
                assert!(std::time::Instant::now() < deadline, "still refused: {e}");
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }
    let shown = ops.ops().pools_get().await.map(wire).unwrap();
    assert_eq!(shown["pools"], pools["pools"]);
    assert_eq!(shown["capacity"], json!({ "standard": 0 }));
}

#[tokio::test(flavor = "multi_thread")]
async fn prices_wait_until_every_node_runs_this_release() {
    let mut c = Cluster::start_with(3, |cfg| {
        cfg.release = if cfg.node_id == 3 { "0.9.0" } else { "1.0.0" }.into();
    })
    .await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    assert_eq!(ops.ops().prices_get().await.map(wire).unwrap(), json!({}));
    let table = |version: u64, rate: u64| {
        json!({ "table": {
            "version": version, "fuelPerVcpuSecond": rate, "vcpuSecond": 100, "gibSecond": 10,
            "connectorGib": 1, "storageGibMonth": 2, "egressGib": 3,
        } })
    };
    let err = ops
        .ops()
        .prices_set(typed(table(1, 1_000_000_000)["table"].clone()), None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("UPGRADE_PENDING"), "{err}");
    assert!(
        matches!(err, calimero_client::Error::Api { status: 409, .. }),
        "{err}"
    );
    c.restart(2, |cfg| cfg.release = "1.0.0".into()).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match ops
            .ops()
            .prices_set(
                typed(table(1, 1_000_000_000)["table"].clone()),
                Some(&common::operator_sign),
            )
            .await
        {
            Ok(_) => break,
            Err(e) => {
                assert!(std::time::Instant::now() < deadline, "still refused: {e}");
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }
    assert_eq!(
        ops.ops().prices_get().await.map(wire).unwrap(),
        table(1, 1_000_000_000)["table"]
    );
    // A version that does not follow the stored one, and a zero rate, are refused after signing.
    for (bad, code) in [
        (table(1, 1_000_000_000), "REJECTED"),
        (table(2, 0), "REJECTED"),
    ] {
        let err = ops
            .ops()
            .prices_set(typed(bad["table"].clone()), Some(&common::operator_sign))
            .await
            .unwrap_err();
        assert_eq!(err.code(), Some(code), "{err}");
    }
    assert_eq!(
        ops.ops().prices_get().await.map(wire).unwrap()["version"],
        1
    );
}
