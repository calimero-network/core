//! Usage: metered runs, usage in the log and to the owner, and who may read it.

use super::*;

/// `family`'s value for `app` on each node (0 for a stopped node or none), summed over
/// the series whose labels contain `select` (`""`: all of them).
async fn metric_on_each_node(c: &Cluster, family: &str, app: &str, select: &str) -> Vec<f64> {
    series_on_each_node(c, family, &[&format!("app=\"{app}\""), select]).await
}

/// `family`'s value on each node (0 for a stopped node or none), summed over the series whose
/// labels contain every one of `select`.
async fn series_on_each_node(c: &Cluster, family: &str, select: &[&str]) -> Vec<f64> {
    let http = reqwest::Client::new();
    let mut out = Vec::new();
    for r in &c.nodes {
        let Some(r) = r else {
            out.push(0.0);
            continue;
        };
        let text = http
            .get(format!("http://{}/metrics", r.metrics_addr.unwrap()))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        out.push(
            text.lines()
                .filter(|l| {
                    l.starts_with(&format!("{family}{{")) && select.iter().all(|s| l.contains(s))
                })
                .map(|l| l.rsplit(' ').next().unwrap().parse::<f64>().unwrap())
                .sum(),
        );
    }
    out
}

/// An action counts once per attempt, on the leader that ran it, in
/// `calimero_app_calls_total{kind="action"}`, and what the attempt used goes into the app's
/// usage book, the same on every replica, which the developer's daily fuel cap reads: an
/// action's fuel alone takes a developer over its cap. A call that times out is no
/// mutation call, but its CPU is in the counters and the fuel it burned up to its deadline
/// is in the book as one run.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn actions_and_timed_out_calls_are_metered() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
        cfg.budget = Some(calimero_app_host::Budget {
            fuel: u64::MAX,
            ..calimero_app_host::Budget::call()
        });
    })
    .await;
    metered_runs_everywhere(&c).await;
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
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "acme", "value": "acme.com" })),
            None,
            None,
        )
        .await
        .unwrap();
    let leader = c.app_leader(&app).unwrap();
    let book = |answers: &[Value]| {
        assert!(
            answers.iter().all(|a| *a == answers[0]),
            "replicas differ: {answers:#?}"
        );
        usage_totals(&answers[0])
    };
    let (runs0, fuel0) =
        book(&usage_on_every_node(&c, &mut pk, &app, c.applied_on(leader, &app)).await);
    let calls = |kind: &'static str| {
        let (c, app) = (&c, &app);
        async move {
            metric_on_each_node(
                c,
                "calimero_app_calls_total",
                app,
                &format!("kind=\"{kind}\""),
            )
            .await
        }
    };
    assert_eq!(calls("action").await.iter().sum::<f64>(), 0.0);

    // An action that fails with an app error: one attempt, then `onActionFailed` (a call).
    let _r = alice
        .apps()
        .call(&app, "explode", Some(json!({})), None, None)
        .await
        .unwrap();
    let f = eventually(&alice, &app, "actionFailures", json!({}), |f| {
        f["explode"].is_string()
    })
    .await;
    let (runs1, fuel1) =
        book(&usage_on_every_node(&c, &mut pk, &app, c.applied_on(leader, &app)).await);
    assert_eq!(
        runs1,
        runs0 + 3,
        "the call that started it, its one attempt and onActionFailed"
    );
    assert!(fuel1 > fuel0);
    let actions = calls("action").await;
    assert_eq!(actions.iter().sum::<f64>(), 1.0, "{actions:?}");
    assert_eq!(
        actions[leader], 1.0,
        "counted on the leader that ran it: {actions:?}"
    );

    // The handler's own fuel, called the same way by hand: the action's attempt is what the
    // round added past it (an earlier release added the handler's alone).
    let _r = alice
        .apps()
        .call(
            &app,
            "onActionFailed",
            Some(json!({
                "actionId": f["explode"].as_str().unwrap().split('|').next().unwrap(),
                "method": "explode",
                "reason": f["explode"].as_str().unwrap().split_once('|').unwrap().1,
            })),
            None,
            None,
        )
        .await
        .unwrap();
    let (runs2, fuel2) =
        book(&usage_on_every_node(&c, &mut pk, &app, c.applied_on(leader, &app)).await);
    assert_eq!(runs2, runs1 + 1);
    let handler_fuel = fuel2 - fuel1;
    assert!(
        fuel1 - fuel0 > handler_fuel,
        "the attempt's fuel is in the book: the round added {}, the handler alone {handler_fuel}",
        fuel1 - fuel0
    );
    assert_eq!(
        calls("action").await.iter().sum::<f64>(),
        1.0,
        "a call is no action"
    );

    // A call that times out: no mutation call, its CPU counted, its fuel in the book.
    let mutations = calls("mutation").await.iter().sum::<f64>();
    let cpu: f64 = metric_on_each_node(&c, "calimero_app_wasm_cpu_seconds_total", &app, "")
        .await
        .iter()
        .sum();
    let e = call_once(&alice, &app, "spin", "spin-1").await.unwrap_err();
    assert_eq!(e.code(), Some("TIMEOUT"), "{e}");
    let (runs3, fuel3) =
        book(&usage_on_every_node(&c, &mut pk, &app, c.applied_on(leader, &app)).await);
    assert_eq!(runs3, runs2 + 1, "the timed-out call is one run");
    assert!(
        fuel3 > fuel2,
        "the fuel it burned up to its deadline is in the book"
    );
    assert_eq!(
        calls("mutation").await.iter().sum::<f64>(),
        mutations,
        "a timeout is no mutation call"
    );
    let cpu_after: f64 = metric_on_each_node(&c, "calimero_app_wasm_cpu_seconds_total", &app, "")
        .await
        .iter()
        .sum();
    assert!(cpu_after > cpu, "its CPU is counted: {cpu} -> {cpu_after}");

    // The fuel cap reads the book: set just above today's fuel, a call runs, times out, and
    // the fuel it burned alone takes the developer over, so the next call is refused (an
    // earlier release let it run).
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;
    let used = figure(&developer_usage(&alice, &app).await["developerFuelToday"]);
    assert_eq!(
        used, fuel3,
        "the developer's only app: its book is the cap's figure"
    );
    set_fuel_limit(&ops, used + 1).await;
    fuel_limit_everywhere(&c, used + 1).await;
    let e = call_once(&alice, &app, "spin", "spin-2").await.unwrap_err();
    assert_eq!(e.code(), Some("TIMEOUT"), "{e}");
    let (_, fuel4) =
        book(&usage_on_every_node(&c, &mut pk, &app, c.applied_on(leader, &app)).await);
    assert!(fuel4 > used + 1, "{fuel4}");
    let refused = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "v" })),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Some("QUOTA_EXCEEDED"), "{refused}");
}

/// A call that times out on a state an entry committed past while it ran is built again on
/// the newer state, and runs, and times out, again: both runs burned fuel, so both are in the
/// usage book (`componentUnloggedRun` each). An earlier build kept only the last run's usage.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_timed_out_call_built_again_is_metered_for_every_run() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.budget = Some(calimero_app_host::Budget {
            fuel: u64::MAX,
            ..calimero_app_host::Budget::call()
        });
    })
    .await;
    metered_runs_everywhere(&c).await;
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
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "1" })),
            None,
            None,
        )
        .await
        .unwrap();
    let leader = c.app_leader(&app).unwrap();
    let g = hosted_on(&c, leader, &app).await;
    let (runs0, _) =
        usage_totals(&usage_on_every_node(&c, &mut pk, &app, c.applied_on(leader, &app)).await[0]);
    let before = g.applied();
    // While `spin` runs to its wall clock (`CALL_WALL_CLOCK`), an entry from outside the
    // proposal lock commits: the timed-out reply was built below the read index, so the
    // call is built, and runs, again.
    let stamp = g.read_local(|m, _| m.state.component.head.last_ts_ms);
    let sweep =
        calimero_node::component::encode_entry(&calimero_node::component::ComponentCmd::Sweep {
            ts_ms: stamp,
        });
    let (spun, written) = tokio::join!(call_once(&alice, &app, "spin", "spin-again"), async {
        tokio::time::sleep(calimero_app_host::CALL_WALL_CLOCK / 3).await;
        g.write(sweep).await
    });
    let e = spun.unwrap_err();
    assert_eq!(e.code(), Some("TIMEOUT"), "{e}");
    let (swept_at, _out) = written.unwrap();
    assert!(
        swept_at > before,
        "the entry committed past the first build"
    );
    let target = before + 3;
    let answers = usage_on_every_node(&c, &mut pk, &app, target).await;
    assert!(
        answers.iter().all(|a| *a == answers[0]),
        "replicas differ: {answers:#?}"
    );
    let (runs1, _) = usage_totals(&answers[0]);
    assert_eq!(
        runs1,
        runs0 + 2,
        "both timed-out runs are in the book, the first one's too"
    );
    assert_eq!(
        g.applied(),
        target,
        "the entry from outside and one usage entry per run, nothing else"
    );
}

/// Waits until every running node has applied what the app's leader has: a
/// replica's own applied state then holds every run that committed.
async fn applied_everywhere(c: &Cluster, app: &str) {
    let target = c.applied_on(c.app_leader(app).unwrap(), app);
    for i in (0..c.nodes.len()).filter(|i| c.nodes[*i].is_some()) {
        let g = hosted_on(c, i, app).await;
        crate::harness::poll::until(
            crate::harness::poll::EVENTUALLY,
            &format!("node {i} never applied {target}"),
            || g.applied() >= target,
        )
        .await;
    }
}

/// Each running node's own answer for the app's usage, once it applied `target`.
async fn usage_on_every_node(
    c: &Cluster,
    pk: &mut SoftAuthenticator,
    app: &str,
    target: u64,
) -> Vec<Value> {
    let mut out = Vec::new();
    for i in 0..c.nodes.len() {
        if c.nodes[i].is_none() {
            continue;
        }
        let g = hosted_on(c, i, app).await;
        crate::harness::poll::until(
            Duration::from_secs(30),
            &format!("node {i} applied {target}"),
            || g.applied() >= target,
        )
        .await;
        let cl = c.client(i);
        let _s = cl.sign_in(pk).await.unwrap();
        out.push(app_usage(&cl, app).await);
    }
    out
}

/// Every logged run's usage is in its entry, and a replica only adds up what
/// the entries say. A replica that installed a snapshot, and the replicas left after
/// the leader goes, answer the same book, wall-clock milliseconds included, and it
/// counts each run once: the `init`, every call that committed and the tick.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn usage_survives_a_leader_change_and_a_snapshot_install() {
    let mut c = Cluster::start_with(3, |cfg| cfg.raft.snapshot_every = 20).await;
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
    let leader = c.app_leader(&app).unwrap();
    let lagging = (leader + 1) % 3;
    let other = (leader + 2) % 3;
    let mut calls = 0;
    for v in ["a", "b", "c"] {
        set(&alice, &app, v).await.unwrap();
        calls += 1;
    }
    let lagging_applied = c.applied_on(lagging, &app);
    c.stop(lagging).await;

    // While it is down: a tick, and enough calls that the leader's log no longer
    // reaches back to it (it keeps 100 entries past a snapshot).
    c.advance_all(HOUR);
    let cl = c.client(other);
    let _s = cl.sign_in(&mut pk).await.unwrap();
    let _t = beats_reach(&cl, &app, 1, 10).await;
    for _ in 0..300 {
        let _id = new_id(&cl, &app).await;
        calls += 1;
    }
    {
        let g = c.nodes[leader].as_ref().unwrap().node.hosted(&app).unwrap();
        g.snapshot_now().await.unwrap();
    }
    c.restart(lagging, |cfg| {
        cfg.raft.snapshot_every = 1_000_000;
        cfg.clock_offset_ms = HOUR;
    })
    .await;
    let target = c.applied_on(leader, &app);
    let group = hosted_on(&c, lagging, &app).await;
    let node = &c.nodes[lagging].as_ref().unwrap().node;
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let snapshot = || {
        node.engine
            .snapshot_file(group.id())
            .unwrap()
            .map(|(index, _, _)| index)
    };
    while group.applied() < target || snapshot().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "node {lagging} did not catch up"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        snapshot().is_some_and(|i| i > lagging_applied),
        "no snapshot installed"
    );
    drop(group);

    let answers = usage_on_every_node(&c, &mut pk, &app, target).await;
    assert_eq!(answers.len(), 3);
    assert!(
        answers.iter().all(|a| *a == answers[0]),
        "replicas differ: {answers:#?}"
    );
    let (runs, fuel) = usage_totals(&answers[0]);
    assert_eq!(
        runs,
        1 + calls + 1,
        "init, the calls and the tick, once each"
    );
    assert!(fuel > 0, "{answers:#?}");

    // The leader goes; the two left elect one and take more calls.
    c.stop(leader).await;
    let survivor = c.client(other);
    let _s = survivor.sign_in(&mut pk).await.unwrap();
    for v in ["d", "e", "f", "g", "h"] {
        set(&survivor, &app, v).await.unwrap();
        calls += 1;
    }
    let new_leader = c.app_leader(&app).expect("a new leader");
    let target = c.applied_on(new_leader, &app);
    let answers = usage_on_every_node(&c, &mut pk, &app, target).await;
    assert_eq!(answers.len(), 2);
    assert_eq!(
        answers[0], answers[1],
        "replicas differ after the leader change"
    );
    let (runs_after, fuel_after) = usage_totals(&answers[0]);
    assert_eq!(runs_after, 1 + calls + 1);
    assert!(fuel_after > fuel);
}

/// An app's usage is its owner's and its organization's admins' to read; a
/// member gets 403, someone who doesn't reach the app 404.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_the_owner_and_org_admins_read_an_apps_usage() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (carol, _c) = signed_up(&c, 1, "carol").await;
    let (dave, _d) = signed_up(&c, 2, "dave").await;
    let (eve, _e) = signed_up(&c, 0, "eve").await;
    let acme = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    for (who, role) in [(&carol, "member"), (&dave, "admin")] {
        let token = alice
            .orgs()
            .invite_create(&acme, typed(json!({ "role": role })), Some(&mut a))
            .await
            .map(wire)
            .unwrap()["token"]
            .as_str()
            .unwrap()
            .to_owned();
        let _r = who.orgs().invite_redeem(&token).await.unwrap();
    }
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let in_org = alice
        .apps()
        .create(typed(
            json!({ "name": "kv-org", "bundle": &bundle, "org": acme }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let personal = alice
        .apps()
        .create(typed(
            json!({ "name": "kv", "bundle": &bundle, "newOrg": { "name": "Mine" } }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    // The member reaches the org app (its call runs), but its usage is not theirs.
    let _r = carol
        .apps()
        .call(
            &in_org,
            "set",
            Some(json!({ "key": "k", "value": "v" })),
            None,
            None,
        )
        .await
        .unwrap();

    let owner = app_usage(&alice, &in_org).await;
    assert_eq!(figure(&owner["today"]["runs"]), 2, "{owner}");
    assert_eq!(owner["days"].as_array().unwrap().len(), 30, "{owner}");
    let admin = dave.apps().usage(&in_org).await.map(wire).unwrap();
    assert_eq!(figure(&admin["today"]["runs"]), 2, "{admin}");
    let err = carol.apps().usage(&in_org).await.unwrap_err();
    assert_eq!(err.code(), Some("FORBIDDEN"), "{err}");
    let err = eve.apps().usage(&in_org).await.unwrap_err();
    assert_eq!(err.code(), Some("NOT_FOUND"), "{err}");
    let _o = app_usage(&alice, &personal).await;
    for who in [&carol, &dave] {
        let err = who.apps().usage(&personal).await.unwrap_err();
        assert_eq!(err.code(), Some("NOT_FOUND"), "{err}");
    }

    // An admin made a member reads it no longer (403); removed from the org, they
    // no longer reach the app at all (404). Access is judged fresh on every read.
    let dave_id = dave.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = alice
        .orgs()
        .set_member(&acme, &dave_id, OrgRole::Member, Some(&mut a))
        .await
        .unwrap();
    let err = dave.apps().usage(&in_org).await.unwrap_err();
    assert_eq!(err.code(), Some("FORBIDDEN"), "a demoted admin: {err}");
    let _r = alice
        .orgs()
        .remove_member(&acme, &dave_id, Some(&mut a))
        .await
        .unwrap();
    let err = dave.apps().usage(&in_org).await.unwrap_err();
    assert_eq!(err.code(), Some("NOT_FOUND"), "a removed member: {err}");
}

/// An org app's runs are the organization's, not its owner's. An instance made
/// without naming an organization is in the owner's personal organization, so its
/// runs are that organization's too; the owner's `/auth/usage` counts only apps
/// outside any organization, and each organization's admins read its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_org_apps_runs_count_toward_the_org_not_its_owner() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let acme = new_org(&alice, "Acme").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let in_org = alice
        .apps()
        .create(typed(
            json!({ "name": "kv-org", "bundle": &bundle, "org": acme }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    for v in ["a", "b", "c"] {
        set(&alice, &in_org, v).await.unwrap();
    }
    let app_fuel = figure(&app_usage(&alice, &in_org).await["today"]["fuel"]);
    assert!(app_fuel > 0);
    let org = alice.orgs().usage(&acme).await.map(wire).unwrap();
    assert_eq!(figure(&org["developerFuelToday"]), app_fuel, "{org}");
    assert!(figure(&org["developerWritesToday"]) >= 3, "{org}");
    assert_eq!(org["apps"], json!(1), "{org}");
    let me = alice.auth().usage().await.map(wire).unwrap();
    assert_eq!(
        figure(&me["developerFuelToday"]),
        0,
        "the owner paid for the org's app: {me}"
    );

    // One in an organization of her own is that organization's, and only it.
    let personal = alice
        .apps()
        .create(typed(
            json!({ "name": "kv", "bundle": &bundle, "newOrg": { "name": "Mine" } }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    set(&alice, &personal, "p").await.unwrap();
    let mine = figure(&app_usage(&alice, &personal).await["today"]["fuel"]);
    let home = alice.apps().get(&personal).await.map(wire).unwrap()["org"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(home, acme);
    let theirs = alice.orgs().usage(&home).await.map(wire).unwrap();
    assert_eq!(figure(&theirs["developerFuelToday"]), mine, "{theirs}");
    let me = alice.auth().usage().await.map(wire).unwrap();
    assert_eq!(figure(&me["developerFuelToday"]), 0, "{me}");
    let org = alice.orgs().usage(&acme).await.map(wire).unwrap();
    assert_eq!(figure(&org["developerFuelToday"]), app_fuel, "{org}");
}

/// A usage read right after a call counts it, on any node. A replica that has not
/// applied the call yet (its applies are held: `calimero_log::testing::hold_apply`)
/// still answers `GET /apps/{app}/usage` and `GET /orgs/{org}/usage` with it: each
/// app's usage is read at the app group's read index, not from whatever the
/// answering replica applied. See
/// [Reads](https://calimero-network.github.io/core/protocol/reads/#usage).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_usage_read_right_after_a_call_counts_it_on_a_lagging_replica() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let acme = new_org(&alice, "Acme").await;
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "kv-org", "bundle": &bundle, "org": acme }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    set(&alice, &app, "a").await.unwrap();
    applied_everywhere(&c, &app).await;
    let leader = c.app_leader(&app).unwrap();
    let lagging = (0..3).find(|i| *i != leader).unwrap();
    let reader = c.client(lagging);
    let _s = reader.sign_in(&mut pk).await.unwrap();
    let before = usage_totals(&app_usage(&reader, &app).await).0;
    let org_before =
        figure(&reader.orgs().usage(&acme).await.map(wire).unwrap()["developerWritesToday"]);

    let dir = c.configs[lagging].data_dir.clone();
    let group = hosted_on(&c, lagging, &app).await;
    let held_at = group.applied();
    calimero_log::testing::hold_apply(&dir, group.id());
    set(&alice, &app, "b").await.unwrap();
    assert_eq!(
        group.applied(),
        held_at,
        "the replica applied the call while held"
    );

    let runs = usage_totals(&app_usage(&reader, &app).await).0;
    let org_writes =
        figure(&reader.orgs().usage(&acme).await.map(wire).unwrap()["developerWritesToday"]);
    calimero_log::testing::release_apply(&dir, group.id());
    assert_eq!(
        runs,
        before + 1,
        "the app's usage missed the call just made"
    );
    assert!(
        org_writes > org_before,
        "the org's usage missed the call just made: {org_before} then {org_writes}"
    );
}

/// An organization's usage is its admins' (and owner's) to read; a member gets
/// 403, someone outside it 404, and a demoted admin 403 at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_an_orgs_admins_read_its_usage() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (carol, _c) = signed_up(&c, 1, "carol").await;
    let (dave, _d) = signed_up(&c, 2, "dave").await;
    let (eve, _e) = signed_up(&c, 0, "eve").await;
    let acme = new_org(&alice, "Acme").await;
    join_org(&alice, &mut a, &carol, &acme, "member").await;
    join_org(&alice, &mut a, &dave, &acme, "admin").await;

    let owner = alice.orgs().usage(&acme).await.map(wire).unwrap();
    let _fuel = figure(&owner["developerFuelToday"]);
    let admin = dave.orgs().usage(&acme).await.map(wire).unwrap();
    assert_eq!(admin["developerFuelToday"], owner["developerFuelToday"]);
    let err = carol.orgs().usage(&acme).await.unwrap_err();
    assert_eq!(err.code(), Some("FORBIDDEN"), "a member: {err}");
    let err = eve.orgs().usage(&acme).await.unwrap_err();
    assert_eq!(err.code(), Some("NOT_FOUND"), "an outsider: {err}");

    let dave_id = dave.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = alice
        .orgs()
        .set_member(&acme, &dave_id, OrgRole::Member, Some(&mut a))
        .await
        .unwrap();
    let err = dave.orgs().usage(&acme).await.unwrap_err();
    assert_eq!(err.code(), Some("FORBIDDEN"), "a demoted admin: {err}");
}

/// An action's `env::usage` adds to `calimero_app_units_total` under the app's labels and the
/// unit it named, on the leader that ran it alone; a malformed unit counts nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_actions_reported_usage_is_counted_on_the_leader_that_ran_it() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
    })
    .await;
    // `reportedUsage` ships in the release that brings `meteredRuns`.
    metered_runs_everywhere(&c).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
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
    for (unit, amount) in [
        ("tokens_in:m-1", "12"),
        ("Bad Unit", "5"),
        ("tokens_in:m-1", "30"),
    ] {
        let _r = alice
            .apps()
            .call(
                &app,
                "reportUsage",
                Some(json!({ "unit": unit, "amount": amount })),
                None,
                None,
            )
            .await
            .unwrap();
    }
    let counted = crate::harness::poll::eventually(
        crate::harness::poll::EVENTUALLY,
        "both reports counted",
        || async {
            let all = metric_on_each_node(&c, "calimero_app_units_total", &app, "").await;
            if all.iter().sum::<f64>() == 42.0 {
                Ok(all)
            } else {
                Err(all)
            }
        },
    )
    .await;
    let leader = c.app_leader(&app).unwrap();
    assert_eq!(
        counted[leader], 42.0,
        "on the leader that ran them: {counted:?}"
    );
    let named = metric_on_each_node(
        &c,
        "calimero_app_units_total",
        &app,
        "unit=\"tokens_in:m-1\"",
    )
    .await;
    assert_eq!(named, counted, "one series, the unit the app named");
}

/// What an action reports also counts in `calimero_operator_units_total` under each operator's
/// secret its run attaches through a labelled grant, by that label: not through a grant
/// without one, and not for an instance the secret does not reach.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_actions_usage_counts_under_the_label_of_the_operator_secret_it_runs_with() {
    const PREFIX: &str = "https://echo.outbound.test/v1/";
    const HOST: &str = "echo.outbound.test";
    const PACKAGE: &str = "com.calimero.granted-echo";
    const LOOSE: &str = "com.calimero.ungoverned-echo";
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[26; 32]);
    let signer = calimero_bundle::derive_signer_id_did_key(publisher.verifying_key().as_bytes());
    let service =
        calimero_outbound::OutboundService::from_settings(&calimero_outbound::OutboundSettings {
            enabled: true,
            hosts: vec![HOST.to_owned()],
            ..calimero_outbound::OutboundSettings::default()
        })
        .unwrap();
    let c = Cluster::start_with(3, |cfg| {
        cfg.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
        cfg.outbound.clone_from(&service);
    })
    .await;
    metered_runs_everywhere(&c).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let home = home_org(&alice).await;
    for package in [PACKAGE, LOOSE] {
        let mpk = mpk_with_secrets(
            package,
            "0.1.0",
            &kv_wasm(),
            &publisher,
            &[PREFIX],
            Some(&[("ECHO_KEY", HOST)]),
        );
        let _ = alice.packages().upload(mpk, Some(&home)).await.unwrap();
    }
    let mut apps = Vec::new();
    for (name, package) in [("granted", PACKAGE), ("loose", LOOSE)] {
        let request = AppCreateRequest {
            name: Some(name.to_owned()),
            package: Some(package.to_owned()),
            org: Some(home.clone()),
            ..AppCreateRequest::default()
        };
        apps.push(alice.apps().create(request).await.unwrap().app_id);
    }
    let [app, loose] = &apps[..] else {
        unreachable!()
    };
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let put = async |path: &str, body: Value| {
        ops.transport()
            .approved(
                Request::new(Method::PUT, path).json(body),
                None,
                Some(&common::operator_sign),
            )
            .await
            .unwrap()
    };
    let report = async |app: &str, amount: &str| {
        let _r = alice
            .apps()
            .call(
                app,
                "reportUsage",
                Some(json!({ "unit": "tokens_in:m-1", "amount": amount })),
                None,
                None,
            )
            .await
            .unwrap();
    };
    let counted = async |app: &str, total: f64| {
        crate::harness::poll::eventually(
            crate::harness::poll::EVENTUALLY,
            "the app's report counted",
            || async {
                let all = metric_on_each_node(&c, "calimero_app_units_total", app, "").await;
                let sum: f64 = all.iter().sum();
                if sum == total {
                    Ok(())
                } else {
                    Err(sum)
                }
            },
        )
        .await;
    };
    let operator = async || {
        let all = series_on_each_node(&c, "calimero_operator_units_total", &[]).await;
        all.iter().sum::<f64>()
    };

    let _ = put(
        "ops/secrets/ECHO_KEY",
        json!({ "value": "v", "packages": [PACKAGE], "signers": [signer], "hosts": [HOST] }),
    )
    .await;
    // Granted to the instance without a label: attached, but counted under no label.
    let _ = put(&format!("ops/secrets/ECHO_KEY/grants/app:{app}"), json!({})).await;
    report(app, "7").await;
    counted(app, 7.0).await;
    assert_eq!(operator().await, 0.0, "an unlabelled grant counts nothing");

    // Also granted to its owner's account under a label: counted there; the instance the
    // secret does not reach counts nothing.
    let account = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = put(
        &format!("ops/secrets/ECHO_KEY/grants/account:{account}"),
        json!({ "label": "ws_1" }),
    )
    .await;
    report(app, "12").await;
    report(loose, "5").await;
    counted(app, 19.0).await;
    counted(loose, 5.0).await;
    let labelled = series_on_each_node(
        &c,
        "calimero_operator_units_total",
        &[
            "secret=\"ECHO_KEY\"",
            "label=\"ws_1\"",
            "unit=\"tokens_in:m-1\"",
        ],
    )
    .await;
    let leader = c.app_leader(app).unwrap();
    assert_eq!(
        labelled[leader], 12.0,
        "on the leader that ran it: {labelled:?}"
    );
    assert_eq!(operator().await, 12.0, "no other series");
}
