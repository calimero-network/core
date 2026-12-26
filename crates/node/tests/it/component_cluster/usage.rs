//! Usage: metered runs, usage in the log and to the owner, and who may read it.

use super::*;

/// `family`'s value for `app` on each node (0 for a stopped node or none), summed over
/// the series whose labels contain `select` (`""`: all of them).
async fn metric_on_each_node(c: &Cluster, family: &str, app: &str, select: &str) -> Vec<f64> {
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
                    l.starts_with(&format!("{family}{{"))
                        && l.contains(&format!("app=\"{app}\""))
                        && l.contains(select)
                })
                .map(|l| l.rsplit(' ').next().unwrap().parse::<f64>().unwrap())
                .sum(),
        );
    }
    out
}

/// A call's fuel in the usage tests: more than `spin` can burn before its wall clock, so it
/// times out, and few enough that a day of such calls sums without saturating.
const SPIN_FUEL: u64 = 1_000_000_000_000;

/// An action counts once per attempt, on the leader that ran it, in
/// `calimero_app_calls_total{kind="action"}`, and what the attempt used goes into the app's
/// usage book, the same on every replica, which the developer's daily fuel cap reads: an
/// action's fuel alone takes a developer over its cap. A call that times out is no
/// mutation call, but its CPU is in the counters and its whole fuel budget (the epoch stopped
/// it, so the engine cannot know less) is in the book as one run.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn actions_and_timed_out_calls_are_metered() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
        cfg.budget = Some(calimero_app_host::Budget {
            fuel: SPIN_FUEL,
            ..calimero_app_host::Budget::call()
        });
    })
    .await;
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
        .call(&app, "explode", Some(json!({})), None, None, None)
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
    assert_eq!(
        fuel3 - fuel2,
        SPIN_FUEL,
        "the epoch stopped it: its whole fuel budget is in the book"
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
    assert_eq!(fuel4, used + SPIN_FUEL, "{fuel4}");
    let refused = alice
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
    assert_eq!(refused.code(), Some("QUOTA_EXCEEDED"), "{refused}");
}

/// The newest cluster version below the one that brings `Feature::CallUnits`.
const BEFORE_CALL_UNITS: &str = "1.0.3";

/// Runs, and call units, over every day of `app`'s usage book, which every node answers alike.
async fn book_units(c: &Cluster, pk: &mut SoftAuthenticator, app: &str) -> (u64, u64) {
    let applied = c.applied_on(c.app_leader(app).unwrap(), app);
    let answers = usage_on_every_node(c, pk, app, applied).await;
    assert!(
        answers.iter().all(|a| *a == answers[0]),
        "replicas differ: {answers:#?}"
    );
    let days = answers[0]["days"].as_array().unwrap().iter();
    days.chain([&answers[0]["today"]])
        .fold((0, 0), |(runs, units), d| {
            (
                runs + figure(&d["runs"]),
                units + d.get("callUnits").map_or(0, figure),
            )
        })
}

/// `calimero_app_call_units_total` of `app` by kind, summed over the nodes.
async fn metered_units(c: &Cluster, app: &str, kind: &str) -> u64 {
    let label = format!("kind=\"{kind}\"");
    let each = metric_on_each_node(c, "calimero_app_call_units_total", app, &label).await;
    each.iter().sum::<f64>() as u64
}

/// Below the cluster version that brings them no entry carries call units; from it on, each
/// run in the usage book adds its own: one for a small write, one per 4 KiB for a large one, by
/// its fuel for one that timed out (none where its entry was not appended), one for a failed
/// action's attempt, for each side of a call between apps, one for `init`, and none for a
/// replayed key. The nodes' counters add up to the book. A view is in the counters alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn call_units_are_in_the_book_and_the_counters_once_every_node_counts_them() {
    let c = Cluster::start_with(3, |cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(BEFORE_CALL_UNITS));
        cfg.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
        cfg.budget = Some(calimero_app_host::Budget {
            fuel: SPIN_FUEL,
            ..calimero_app_host::Budget::call()
        });
    })
    .await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let mut apps = Vec::new();
    for name in ["kv", "other"] {
        let made = alice
            .apps()
            .create(typed(json!({ "name": name, "bundle": &bundle })))
            .await
            .unwrap();
        apps.push(made.app_id);
    }
    let (app, other) = (&apps[0], &apps[1]);
    let write = |method: &'static str, args: Value, key: Option<&'static str>| {
        let alice = &alice;
        async move {
            let _r = alice
                .apps()
                .call(app, method, Some(args), key, None, None)
                .await
                .unwrap();
        }
    };
    let small = json!({ "key": "k", "value": "v" });
    write("set", small.clone(), None).await;
    let (runs, units) = book_units(&c, &mut pk, app).await;
    assert_eq!((runs, units), (2, 0), "`init` and a write, without units");
    assert_eq!(metered_units(&c, app, "mutation").await, 0);

    common::egress::activate(&c).await;
    write("set", small.clone(), Some("once")).await;
    let after_small = book_units(&c, &mut pk, app).await;
    assert_eq!(after_small, (3, 1));
    write("set", small, Some("once")).await;
    assert_eq!(book_units(&c, &mut pk, app).await, after_small, "a replay");

    // Its first run is thrown away as another entry commits before it; the second stands.
    let leader = &c.nodes[c.app_leader(app).unwrap()].as_ref().unwrap().node;
    let conflicts = || leader.conflicts.load(std::sync::atomic::Ordering::Relaxed);
    let conflicted = conflicts();
    leader.conflict_next_call();
    write("set", json!({ "key": "k", "value": "w" }), None).await;
    assert_eq!(conflicts(), conflicted + 1);
    assert_eq!(book_units(&c, &mut pk, app).await, (4, 2));
    assert_eq!(metered_units(&c, app, "mutation").await, 2);

    let large = json!({ "key": "k", "value": "v".repeat(20_000) });
    write("put", large, None).await;
    let (runs, units) = book_units(&c, &mut pk, app).await;
    assert_eq!((runs, units), (5, 2 + 5), "20,000 bytes fill five units");

    let e = call_once(&alice, app, "spin", "spin-1").await.unwrap_err();
    assert_eq!(e.code(), Some("TIMEOUT"), "{e}");
    let timed_out = SPIN_FUEL / 10_000_000;
    let (runs, units) = book_units(&c, &mut pk, app).await;
    assert_eq!((runs, units), (6, 7 + timed_out));
    assert_eq!(metered_units(&c, app, "mutation").await, units);

    leader.oversize_next_usage();
    let e = call_once(&alice, app, "spin", "spin-2").await.unwrap_err();
    assert_eq!(e.code(), Some("TIMEOUT"), "{e}");
    let unlogged = book_units(&c, &mut pk, app).await;
    assert_eq!(unlogged, (runs, units), "its entry was not appended");
    assert_eq!(metered_units(&c, app, "mutation").await, units);

    // The call that starts it, its one attempt and `onActionFailed`.
    write("explode", json!({}), None).await;
    let _f = eventually(&alice, app, "actionFailures", json!({}), |f| {
        f["explode"].is_string()
    })
    .await;
    let (runs, units) = book_units(&c, &mut pk, app).await;
    assert_eq!((runs, units), (9, 10 + timed_out));
    assert_eq!(metered_units(&c, app, "action").await, 1);
    assert_eq!(metered_units(&c, app, "mutation").await, units - 1);

    // A call between apps is one run on each.
    let relayed = json!({ "app": other, "key": "from", "value": "kv" });
    write("relay", relayed, None).await;
    let _v = eventually(&alice, other, "get", json!({ "key": "from" }), |v| {
        *v == json!("kv")
    })
    .await;
    assert_eq!(
        book_units(&c, &mut pk, app).await,
        (runs + 1, units + 1),
        "the sender's own run"
    );
    let (_, received) = book_units(&c, &mut pk, other).await;
    assert_eq!(received, 1, "the delivered call, on the app it called");
    assert_eq!(metered_units(&c, other, "mutation").await, 1);
    assert_eq!(metered_units(&c, other, "followup").await, 0);

    let made = alice
        .apps()
        .create(typed(json!({ "name": "new", "bundle": &bundle })))
        .await
        .unwrap();
    assert_eq!(
        book_units(&c, &mut pk, &made.app_id).await,
        (1, 1),
        "`init`"
    );
    assert_eq!(metered_units(&c, &made.app_id, "mutation").await, 1);

    // A view: no run in the book, its units on the node that ran it.
    let views = metered_units(&c, app, "view").await;
    let _v = strong_view(&alice, app, "get", json!({ "key": "k" })).await;
    assert_eq!(metered_units(&c, app, "view").await, views + 1);
    assert_eq!(book_units(&c, &mut pk, app).await, (runs + 1, units + 1));
}

/// A timer's tick has its units under `followup`, in the book and in the counters: one for a
/// tick that ends well, and by its fuel for each run of one that timed out.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_ticks_call_units_are_followups_and_so_are_a_timed_out_ones() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
        cfg.budget = Some(calimero_app_host::Budget {
            fuel: SPIN_FUEL,
            wall_clock: Duration::from_millis(300),
            ..calimero_app_host::Budget::call()
        });
    })
    .await;
    common::egress::activate(&c).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let body = json!({ "name": "kv", "bundle": bundle });
    let app = alice.apps().create(typed(body)).await.unwrap().app_id;
    c.advance_all(HOUR);
    let _rows = beats_reach(&alice, &app, 1, 10).await;
    assert_eq!(
        book_units(&c, &mut pk, &app).await,
        (2, 2),
        "`init`, a tick"
    );
    assert_eq!(metered_units(&c, &app, "followup").await, 1);

    // Ticks spin past their deadline until the stall ends, then the slot runs well.
    let stall = json!({ "ms": (HOUR + 1500).to_string() });
    let _until = (alice.apps())
        .call(&app, "stallBeats", Some(stall), None, None, None)
        .await
        .unwrap();
    c.advance_all(HOUR);
    let _rows = beats_reach(&alice, &app, 2, 10).await;
    let (runs, units) = book_units(&c, &mut pk, &app).await;
    let timed_out = runs - 4; // beside `init`, two ticks and the stall
    assert!(timed_out > 0, "no tick timed out");
    let spun = timed_out * (SPIN_FUEL / 10_000_000);
    assert_eq!(units, 4 + spun);
    assert_eq!(metered_units(&c, &app, "followup").await, 2 + spun);
    assert_eq!(metered_units(&c, &app, "mutation").await, 2);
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
        g.write(sweep, calimero_log::testing::soon()).await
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

/// A call that times out logs what it used in its own turn, so it is answered while the calls
/// queued behind it on the app still wait for theirs, each of which may take its whole budget.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_timed_out_call_is_answered_before_the_calls_queued_behind_it_run() {
    const CALLS: u64 = 4;
    let c = Cluster::start_with(1, |cfg| {
        cfg.budget = Some(calimero_app_host::Budget {
            fuel: u64::MAX,
            wall_clock: Duration::from_millis(600),
            ..calimero_app_host::Budget::call()
        });
    })
    .await;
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
    set(&alice, &app, "warm").await.unwrap();
    let node = &c.nodes[0].as_ref().unwrap().node;
    let (runs0, _) = usage_totals(&app_usage(&alice, &app).await);
    let before = node.logged_runs();
    let keys: Vec<String> = (0..CALLS).map(|i| format!("spin-{i}")).collect();
    let mut calls: futures_util::stream::FuturesUnordered<_> = keys
        .iter()
        .map(|key| call_once(&alice, &app, "spin", key))
        .collect();
    let first = calls.next().await.unwrap();
    let started = node.logged_runs() - before;
    assert_eq!(first.unwrap_err().code(), Some("TIMEOUT"));
    assert!(
        started < CALLS,
        "the first answer came once all {started} calls had started"
    );
    while let Some(answer) = calls.next().await {
        assert_eq!(answer.unwrap_err().code(), Some("TIMEOUT"));
    }
    let (runs1, _) = usage_totals(&app_usage(&alice, &app).await);
    assert_eq!(runs1, runs0 + CALLS, "each call is in the book once");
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
    let lagging_applied = c.caught_up_on(lagging, &app).await;
    c.stop(lagging).await;

    // While it is down: a tick and some calls, then the two live nodes snapshot and purge
    // their logs, so only a snapshot brings the lagging one up.
    c.advance_all(HOUR);
    let cl = c.client(other);
    let _s = cl.sign_in(&mut pk).await.unwrap();
    let _t = beats_reach(&cl, &app, 1, 10).await;
    for _ in 0..5 {
        let _id = new_id(&cl, &app).await;
        calls += 1;
    }
    let behind = c.applied_on(leader, &app);
    for i in [leader, other] {
        let g = hosted_on(&c, i, &app).await;
        g.snapshot_through(behind, Duration::from_secs(30))
            .await
            .unwrap();
        g.purge_log_through(behind, Duration::from_secs(30))
            .await
            .unwrap();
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
