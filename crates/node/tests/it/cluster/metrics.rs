//! Metrics and usage: their listener, what they count and time, and app usage
//! billed where the wasm ran.

use super::*;

/// `--metrics-listen`: the same counts as `/ops/metrics`, in plain HTTP on an
/// address of the operator's choosing, for a Prometheus scraper (which cannot
/// open the sealed channel). Off unless configured; it serves nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn metrics_can_be_scraped_on_their_own_listener() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it counts the system voters of a three-node
    // cluster.
    let c = Cluster::start_dense_with(3, |cfg| {
        cfg.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (_app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let addr = c.nodes[0].as_ref().unwrap().metrics_addr.unwrap();
    let http = reqwest::Client::new();
    let r = http
        .get(format!("http://{addr}/metrics"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let text = r.text().await.unwrap();
    assert!(text.contains("calimero_apps 1"), "{text}");
    assert!(text.contains("calimero_system_voters 3"), "{text}");
    let other = http
        .get(format!("http://{addr}/ops/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(other.status(), 404, "only /metrics");
    let default = Cluster::start(3).await;
    assert!(default.nodes[0].as_ref().unwrap().metrics_addr.is_none());
}

/// The control plane's share of a node on `/metrics`: the tenant and session groups it votes
/// in, holds as a learner and leads, their applied entries and state size by family, the root
/// records the control plane grows with, and the read-index requests sent to other leaders.
/// What a deployment compares before and after each scaling step
/// ([placement design](https://github.com/calimero-network/core/blob/master/docs/design/system-group-placement.md)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_control_planes_share_of_a_node_is_on_its_metrics() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it waits for the node it asks to host the
    // organization's group.
    let c = Cluster::start_dense_with(3, |cfg| {
        cfg.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("Metered", None, None)
        .await
        .unwrap()
        .org_id;
    let _ok = alice
        .orgs()
        .metadata(&org, json!({ "m": 1 }))
        .await
        .unwrap();
    let addr = c.nodes[0].as_ref().unwrap().metrics_addr.unwrap();
    let http = reqwest::Client::new();
    let scrape = || async {
        http.get(format!("http://{addr}/metrics"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    };
    let text = harness::poll::eventually(
        harness::poll::EVENTUALLY,
        "the node hosts the organization's group",
        || async {
            let text = scrape().await;
            let hosted: f64 = ["voter", "learner"]
                .iter()
                .filter_map(|role| {
                    sample(
                        &text,
                        "calimero_system_family_groups",
                        &format!("family=\"tenant\",role=\"{role}\""),
                    )
                })
                .sum();
            if hosted >= 1.0 {
                Ok(text)
            } else {
                Err(format!("no tenant group yet: {hosted}"))
            }
        },
    )
    .await;
    let sessions = sample(
        &text,
        "calimero_system_family_groups",
        "family=\"session\",role=\"voter\"",
    )
    .unwrap()
        + sample(
            &text,
            "calimero_system_family_groups",
            "family=\"session\",role=\"learner\"",
        )
        .unwrap();
    assert_eq!(sessions, 4.0, "every session group: {text}");
    for family in ["root", "tenant", "session"] {
        let applied = sample(
            &text,
            "calimero_system_family_applied",
            &format!("family=\"{family}\""),
        );
        assert!(applied.is_some_and(|a| a > 0.0), "{family} applied: {text}");
    }
    assert!(
        sample(&text, "calimero_system_records", "kind=\"accounts\"").is_some_and(|n| n >= 1.0),
        "{text}"
    );
    assert!(
        sample(&text, "calimero_system_records", "kind=\"orgs\"").is_some_and(|n| n >= 1.0),
        "{text}"
    );
    assert!(
        text.contains("calimero_leader_index_requests_total "),
        "{text}"
    );
    // Root's state size is its latest snapshot's: the state is rows, with no checkpoint to
    // measure, and a snapshot carries every row.
    let node = &c.nodes[0].as_ref().unwrap().node;
    node.system
        .snapshot_through(node.system.applied(), std::time::Duration::from_secs(30))
        .await
        .unwrap();
    let text = scrape().await;
    let root = text.lines().find_map(|l| {
        l.strip_prefix("calimero_system_state_bytes ")?
            .parse::<f64>()
            .ok()
    });
    assert!(root.is_some_and(|b| b > 0.0), "root's size: {text}");
    assert!(
        sample(
            &text,
            "calimero_system_family_state_bytes",
            "family=\"root\""
        )
        .is_some_and(|b| b > 0.0),
        "{text}"
    );
}

/// Where a write's time goes and what the sealed envelope costs, on `/metrics`: this node's
/// WAL syncs, its appends to followers, sealed exchanges and handshakes timed apart from the
/// requests they carry, and the system read checks beside their rounds
/// ([Observability](https://calimero-network.github.io/core/operate/observability/#where-a-writes-time-goes)).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_writes_sync_and_appends_and_the_sealed_envelope_are_timed() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice-the-synced").await;
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    for i in 0..3 {
        let _ = alice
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

    // The registries are the process's: any node's text holds every node's.
    let addr = c.nodes[0].as_ref().unwrap().metrics_addr.unwrap();
    let text = reqwest::Client::new()
        .get(format!("http://{addr}/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let plain = |metric: &str| {
        let head = format!("{metric} ");
        text.lines()
            .find_map(|l| l.strip_prefix(&head))
            .map(|v| v.parse::<f64>().unwrap())
            .unwrap_or_else(|| panic!("no `{metric}` in\n{text}"))
    };
    for name in [
        "calimero_log_wal_sync_seconds",
        "calimero_log_synced_write_seconds",
        "calimero_raft_append_seconds",
    ] {
        assert!(text.contains(&format!("# TYPE {name} histogram")), "{name}");
        let n = plain(&format!("{name}_count"));
        assert!(n >= 1.0, "{name}: {n}");
        let all = sample(&text, &format!("{name}_bucket"), "le=\"+Inf\"");
        assert_eq!(all, Some(n), "{name}");
        assert!(plain(&format!("{name}_sum")) > 0.0, "{name}");
    }
    assert!(text.contains("# TYPE calimero_sealed_request_duration_seconds histogram"));
    for endpoint in ["handshake", "exchange"] {
        let labels = format!("endpoint=\"{endpoint}\"");
        let n = sample(
            &text,
            "calimero_sealed_request_duration_seconds_count",
            &labels,
        );
        assert!(n.is_some_and(|n| n >= 1.0), "{endpoint}: {n:?} in\n{text}");
    }
    // An exchange carries a request the router also times, so the envelope's count covers
    // at least the calls made through it.
    let exchanges = sample(
        &text,
        "calimero_sealed_request_duration_seconds_count",
        "endpoint=\"exchange\"",
    )
    .unwrap();
    assert!(exchanges >= 3.0, "{exchanges}");
    let rounds = plain("calimero_system_read_rounds_total");
    let checks = plain("calimero_system_read_checks_total");
    assert!(
        checks >= 1.0 && checks >= rounds,
        "checks {checks}, rounds {rounds}"
    );
    for line in text.lines().filter(|l| {
        l.starts_with("calimero_log_")
            || l.starts_with("calimero_raft_append")
            || l.starts_with("calimero_sealed_")
    }) {
        for secret in [app.as_str(), "set", "alice-the-synced"] {
            assert!(!line.contains(secret), "{secret} in {line}");
        }
    }
}

/// The value of the `metric{labels}` series in a Prometheus text, if present.
/// `labels` is the inside of the braces, in the order the node writes them.
fn sample(text: &str, metric: &str, labels: &str) -> Option<f64> {
    let head = format!("{metric}{{{labels}}} ");
    text.lines()
        .find_map(|l| l.strip_prefix(&head))
        .map(|v| v.parse().unwrap())
}

/// Per-app usage for billing on `/metrics`: each run is counted on the node
/// that ran its WASM (calls and strong views on the app's leader, a stale view
/// on the replica that answered it), never on the replicas that applied the
/// entry, so the cluster's sum is the number of runs. Series are labelled
/// with the app's id, its payer (the organization, or `account:{owner}` for an
/// app from before outside any; one made without naming an organization is in its
/// own organization) and its developer, the payer for an app made from a release
/// directly (`tests/it/deployments.rs` has an instance of a deployment). State
/// bytes are a gauge every replica reports alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn app_usage_is_counted_on_the_node_that_ran_the_wasm() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it reads usage on the app's leader and a
    // follower among the first three nodes.
    let c = Cluster::start_dense_with(3, |cfg| {
        cfg.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice-the-billed").await;
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({ "org": org })).await;
    let (personal, _) = deploy(
        &alice,
        "mine",
        kv_wasm(),
        json!({ "newOrg": { "name": "Mine" } }),
    )
    .await;
    for i in 0..3 {
        let _ = alice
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
    for _ in 0..2 {
        let v = alice
            .apps()
            .view(
                &app,
                "get",
                Some(json!({ "key": "k0" })),
                Some(ViewsRequestConsistency::Strong),
                None,
            )
            .await
            .unwrap();
        assert_eq!(v.result, json!("v"));
    }
    let _ = alice
        .apps()
        .call(
            &personal,
            "set",
            Some(json!({ "key": "a", "value": "b" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();

    // A stale view runs on the replica that answers it, here a follower.
    let leader = c.app_leader(&app).unwrap();
    let follower = (0..3).find(|i| *i != leader).unwrap();
    let applied_on = |i: usize| {
        c.nodes[i]
            .as_ref()
            .unwrap()
            .node
            .hosted(&app)
            .unwrap()
            .applied()
    };
    let at = applied_on(leader);
    let stale = c.nodes[follower]
        .as_ref()
        .unwrap()
        .node
        .view(&calimero_node::node::ViewRequest {
            strong: false,
            min_index: at,
            ..calimero_node::node::ViewRequest::new(
                app.clone(),
                "get".to_owned(),
                json!({ "key": "k0" }),
                calimero_node::types::Caller::Account {
                    account: alice_id.clone(),
                },
            )
        })
        .await
        .unwrap();
    assert_eq!(stale.result, json!("v"));

    // Every replica applied every entry; then each samples its state.
    for i in 0..3 {
        harness::poll::until(
            harness::poll::EVENTUALLY,
            &format!("node {i} applied {at}"),
            || applied_on(i) >= at,
        )
        .await;
    }
    for r in c.nodes.iter().flatten() {
        r.node.sample_usage();
    }
    let http = reqwest::Client::new();
    let mut texts = Vec::new();
    for r in c.nodes.iter().flatten() {
        let addr = r.metrics_addr.unwrap();
        let text = http
            .get(format!("http://{addr}/metrics"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        texts.push(text);
    }
    let in_org = format!("app=\"{app}\",org=\"{org}\",developer=\"{org}\"");
    // Made in an organization of its own, which pays.
    let home = org_of(&alice, &personal).await;
    assert_ne!(home, org);
    let mine = format!("app=\"{personal}\",org=\"{home}\",developer=\"{home}\"");
    let calls = |labels: &str, kind: &str| -> Vec<f64> {
        texts
            .iter()
            .map(|t| {
                sample(
                    t,
                    "calimero_app_calls_total",
                    &format!("{labels},kind=\"{kind}\""),
                )
                .unwrap_or(0.0)
            })
            .collect()
    };
    // `init` and the three `set`s: four mutations in all, not one per replica.
    let mutations = calls(&in_org, "mutation");
    assert_eq!(mutations.iter().sum::<f64>(), 4.0, "{mutations:?}");
    let views = calls(&in_org, "view");
    assert_eq!(views.iter().sum::<f64>(), 3.0, "{views:?}");
    assert!(
        views[follower] >= 1.0,
        "the stale view ran on {follower}: {views:?}"
    );
    assert_eq!(calls(&in_org, "followup").iter().sum::<f64>(), 0.0);
    assert_eq!(calls(&mine, "mutation").iter().sum::<f64>(), 2.0);
    for (i, t) in texts.iter().enumerate() {
        let ran = mutations[i] + views[i];
        let cpu = sample(t, "calimero_app_wasm_cpu_seconds_total", &in_org);
        let memory = sample(t, "calimero_app_wasm_memory_byte_seconds_total", &in_org);
        if ran > 0.0 {
            assert!(cpu.unwrap() > 0.0, "node {i}:\n{t}");
            assert!(memory.unwrap() > 0.0, "node {i}:\n{t}");
        } else {
            assert_eq!(cpu, None, "node {i} ran nothing:\n{t}");
        }
        assert_eq!(
            sample(t, "calimero_app_outbound_requests_total", &in_org),
            None,
            "a series appears once it counts something"
        );
        assert!(t.contains("# TYPE calimero_app_calls_total counter"), "{t}");
        assert!(t.contains("# TYPE calimero_app_state_bytes gauge"), "{t}");
        assert!(
            sample(t, "calimero_app_disk_bytes", &in_org).is_some(),
            "node {i} samples the app's disk:\n{t}"
        );
        let wal = t
            .lines()
            .find_map(|l| l.strip_prefix("calimero_db_wal_bytes "));
        assert!(wal.unwrap().parse::<u64>().unwrap() > 0, "node {i}:\n{t}");
        assert!(!t.contains("alice-the-billed"), "a name leaked:\n{t}");
    }
    let state: Vec<f64> = texts
        .iter()
        .map(|t| sample(t, "calimero_app_state_bytes", &in_org).unwrap())
        .collect();
    assert!(state[0] > 0.0, "{state:?}");
    assert!(
        state.iter().all(|s| *s == state[0]),
        "replicas agree: {state:?}"
    );
    assert_eq!(
        sample(&texts[0], "calimero_app_blob_bytes", &in_org),
        None,
        "no blobs, no series"
    );
}

/// A run's memory is billed at its peak, not at the memory its module declares: a view
/// that holds `PAGES` pages of heap adds at least `PAGES` pages × its run time to
/// `calimero_app_wasm_memory_byte_seconds_total`, more than the declared memory could over
/// the whole request; the same view holding nothing (the control) adds less than half of
/// `PAGES` pages over its request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_runs_memory_is_billed_at_its_peak_not_its_declared_memory() {
    // Under the 1,024 pages a run may hold, with room for what the module starts with.
    const PAGES: u32 = 900;
    const PAGE: f64 = 65_536.0;
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it reads the usage of the one node it asks,
    // which runs the WASM only as a replica.
    let c = Cluster::start_dense_with(1, |cfg| {
        cfg.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let wasm = kv_wasm();
    let declared = calimero_node::usage::declared_memory(&wasm) as f64;
    assert!(
        declared > 0.0 && declared < f64::from(PAGES) * PAGE / 8.0,
        "{declared}"
    );
    let (app, _) = deploy(&alice, "kv", wasm, json!({})).await;
    let org = org_of(&alice, &app).await;
    let labels = format!("app=\"{app}\",org=\"{org}\",developer=\"{org}\"");
    let r = c.nodes[0].as_ref().unwrap();
    let url = format!("http://{}/metrics", r.metrics_addr.unwrap());
    let http = reqwest::Client::new();

    // The memory (byte-seconds) and CPU (seconds) one `hold(pages)` view adds, and how
    // long the request took: the run's wall time is between the two.
    let hold = async |pages: u32| -> (f64, f64, f64) {
        let read = async || {
            let text = http.get(&url).send().await.unwrap().text().await.unwrap();
            let memory = sample(
                &text,
                "calimero_app_wasm_memory_byte_seconds_total",
                &labels,
            );
            let cpu = sample(&text, "calimero_app_wasm_cpu_seconds_total", &labels);
            (memory.unwrap_or(0.0), cpu.unwrap_or(0.0))
        };
        let (memory, cpu) = read().await;
        let started = std::time::Instant::now();
        let answer = r
            .node
            .view(&calimero_node::node::ViewRequest::new(
                app.clone(),
                "hold".to_owned(),
                json!({ "pages": pages }),
                calimero_node::types::Caller::Account {
                    account: alice_id.clone(),
                },
            ))
            .await
            .unwrap();
        let elapsed = started.elapsed().as_secs_f64();
        assert_eq!(
            answer.result,
            // A u64 answers as a string.
            json!((u64::from(pages) * 65_536).to_string()),
            "{:?} {}",
            answer.status,
            answer.error
        );
        let (memory_after, cpu_after) = read().await;
        (memory_after - memory, cpu_after - cpu, elapsed)
    };

    let (memory, cpu, elapsed) = hold(PAGES).await;
    assert!(cpu > 0.0, "{cpu}");
    // Peak × wall, and the wall is at least the CPU time.
    assert!(
        memory >= f64::from(PAGES) * PAGE * cpu,
        "{memory} byte-seconds for {PAGES} pages over {cpu} s of CPU"
    );
    // The declared memory, over even the whole request, bills less.
    assert!(
        memory > declared * elapsed,
        "{memory} byte-seconds, declared {declared} bytes over {elapsed} s"
    );

    // The control: the same view holding nothing is billed far under `PAGES` pages.
    let (memory, _cpu, elapsed) = hold(0).await;
    assert!(memory > 0.0, "{memory}");
    assert!(
        memory < f64::from(PAGES) * PAGE / 2.0 * elapsed,
        "{memory} byte-seconds over {elapsed} s for a run holding nothing"
    );
}

/// What `/ops/metrics` adds for dashboards: requests by route template and
/// status, error codes, latency by route group, Raft per group and disk
/// sizes. No id, name or value reaches a label.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn metrics_count_requests_errors_and_raft_without_naming_anyone() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice-the-metrics-user").await;
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    for i in 0..3 {
        let _ = alice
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
    let refused = alice.apps().get("no-such-app").await.expect_err("404");
    assert_eq!(refused.code(), Some("NOT_FOUND"), "{refused}");

    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let metrics = ops.ops().metrics().await.unwrap();
    let line = |prefix: &str| {
        metrics
            .lines()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("no `{prefix}` in\n{metrics}"))
            .to_owned()
    };
    let calls = line(
        "http_requests_total{method=\"POST\",path=\"/apps/{app}/intents\",status=\"2xx\",group=\"calls\"}",
    );
    let n: u64 = calls.rsplit(' ').next().unwrap().parse().unwrap();
    assert!(n >= 3, "{calls}");
    let _ = line("calimero_http_errors_total{group=\"apps\",code=\"NOT_FOUND\"}");
    let _ = line(
        "http_request_duration_seconds_bucket{method=\"POST\",path=\"/apps/{app}/intents\",status=\"2xx\",group=\"calls\",le=\"+Inf\"}",
    );
    let _ = line("http_request_duration_seconds_count{method=\"POST\",path=\"/internal/raft\"");
    let _ = line("calimero_group_term{group=\"system\"}");
    let _ = line("calimero_group_leader{group=\"system\"}");
    let _ = line("calimero_group_apply_lag{group=\"system\"}");
    let _ = line("storage_disk_usage_bytes{store=\"datastore\"}");
    let _ = line("merod_build_info{version=");
    let _ = line("process_start_time_seconds ");
    if cfg!(target_os = "linux") {
        let _ = line("process_resident_memory_bytes ");
        let _ = line("process_cpu_seconds_total ");
    }
    assert!(metrics.contains("# TYPE http_request_duration_seconds histogram"));
    // Ids are labels of the per-app usage series (`calimero_app_*`) only, which
    // bill an app to its payer; a name or a request's path never is.
    let home = org_of(&alice, &app).await;
    assert!(metrics.contains(&format!("app=\"{app}\",org=\"{home}\"")));
    let elsewhere: String = metrics
        .lines()
        .filter(|l| !l.starts_with("calimero_app_"))
        .collect::<Vec<_>>()
        .join("\n");
    for secret in [app.as_str(), alice_id.as_str()] {
        assert!(
            !elsewhere.contains(secret),
            "{secret} leaked outside the usage series"
        );
    }
    for secret in ["alice-the-metrics-user", "no-such-app"] {
        assert!(
            !metrics.contains(secret),
            "{secret} leaked into the metrics"
        );
    }
}

/// How long WASM runs take, by kind and by part (`calimero_wasm_run_phase_seconds`), and how
/// a logged call's time splits between its run and its commit, on `/metrics`. Labels are kinds and phases,
/// never the app or the method.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wasm_runs_and_a_calls_run_and_commit_are_timed() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice-the-timed").await;
    let (app, _) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
    let _ = alice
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
    let v = alice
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
    assert_eq!(v.result, json!("v"));

    // The registry is the process's: any node's text holds every node's runs.
    let addr = c.nodes[0].as_ref().unwrap().metrics_addr.unwrap();
    let text = reqwest::Client::new()
        .get(format!("http://{addr}/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(text.contains("# TYPE calimero_wasm_run_duration_seconds histogram"));
    assert!(text.contains("# TYPE calimero_call_phase_duration_seconds histogram"));
    for kind in ["init", "call", "view"] {
        let labels = format!("kind=\"{kind}\"");
        let n = sample(&text, "calimero_wasm_run_duration_seconds_count", &labels);
        assert!(n.is_some_and(|n| n >= 1.0), "{kind}: {n:?} in\n{text}");
        let all = sample(
            &text,
            "calimero_wasm_run_duration_seconds_bucket",
            &format!("{labels},le=\"+Inf\""),
        );
        assert_eq!(all, n, "{kind}");
        let sum = sample(&text, "calimero_wasm_run_duration_seconds_sum", &labels);
        assert!(sum.is_some_and(|s| s > 0.0), "{kind}: {sum:?}");
    }
    for phase in ["run", "commit"] {
        let labels = format!("phase=\"{phase}\"");
        let n = sample(&text, "calimero_call_phase_duration_seconds_count", &labels);
        assert!(n.is_some_and(|n| n >= 1.0), "{phase}: {n:?} in\n{text}");
        let sum = sample(&text, "calimero_call_phase_duration_seconds_sum", &labels);
        assert!(sum.is_some_and(|s| s > 0.0), "{phase}: {sum:?}");
    }
    // Every run's time by part: a view's preparation and hand-off, then the engine's four.
    assert!(text.contains("# TYPE calimero_wasm_run_phase_seconds histogram"));
    for phase in [
        "prepare",
        "dispatch",
        "store",
        "instantiate",
        "call",
        "finish",
    ] {
        let labels = format!("phase=\"{phase}\"");
        let n = sample(&text, "calimero_wasm_run_phase_seconds_count", &labels);
        assert!(n.is_some_and(|n| n >= 1.0), "{phase}: {n:?} in\n{text}");
        let sum = sample(&text, "calimero_wasm_run_phase_seconds_sum", &labels);
        assert!(sum.is_some_and(|s| s > 0.0), "{phase}: {sum:?}");
    }
    for line in text
        .lines()
        .filter(|l| l.starts_with("calimero_wasm_run_") || l.starts_with("calimero_call_phase_"))
    {
        for secret in [app.as_str(), "set", "get"] {
            assert!(!line.contains(secret), "{secret} in {line}");
        }
    }
}
