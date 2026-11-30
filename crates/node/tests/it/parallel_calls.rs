//! Calls of one app run their guests at once (`calimero_log::Group::propose_parallel`), each
//! on the state ahead of the log when it began, and are appended in that order, each checked
//! against the state it follows. Through a 3-node cluster and the kv fixture.
//! Spec: [Parallel runs within one app](https://calimero-network.github.io/core/protocol/write-path/#parallel-runs-within-one-app)

use std::sync::Arc;

use calimero_client::{Client, Session};
use calimero_node::Node;
use serde_json::{json, Value};

use crate::common::{self, signed_up, typed, Cluster};
use crate::component_cluster::strong_view;

/// The app's callers: a client per writer on the app's leader, signed in as its owner.
#[derive(Clone)]
struct Writers {
    url: String,
    session: Session,
}

impl Writers {
    async fn client(&self) -> Client {
        let cl = Client::connect(
            &self.url,
            calimero_client::Policy {
                allow_mock: true,
                ..calimero_client::Policy::default()
            },
        )
        .unwrap();
        cl.use_session(self.session.clone()).await;
        cl
    }
}

/// A signed-up owner with a kv app: a client on the app's leader, the app, the leader node and
/// its writers.
async fn kv_app(c: &Cluster) -> (Client, String, Arc<Node>, Writers) {
    let (owner, _pk) = signed_up(c, 0, "owner").await;
    let bundle = owner
        .packages()
        .bundle_put(common::component("fixture-kv"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = owner
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let _warm = owner
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "warm", "value": "1" })),
            None,
            None,
        )
        .await
        .unwrap();
    let leader = crate::harness::poll::found(
        crate::harness::poll::EVENTUALLY,
        &format!("a leader of {app}"),
        || c.app_leader(&app),
    )
    .await;
    let node = Arc::clone(&c.nodes[leader].as_ref().unwrap().node);
    let writers = Writers {
        url: c.urls[leader].clone(),
        session: owner.session().await.unwrap(),
    };
    (writers.client().await, app, node, writers)
}

/// Calls `method` with `args` from `writers` tasks, `each` times apiece, all on the app's
/// leader; `args(w, i)` names writer `w`'s `i`th call. Every call must answer.
async fn call_all(
    on: &Writers,
    app: &str,
    writers: usize,
    each: usize,
    method: &'static str,
    args: impl Fn(usize, usize) -> Value + Send + Sync + 'static,
) -> Vec<Value> {
    let args = Arc::new(args);
    let tasks: Vec<_> = (0..writers)
        .map(|w| {
            let (on, app, args) = (on.clone(), app.to_owned(), Arc::clone(&args));
            tokio::spawn(async move {
                let cl = on.client().await;
                let mut results = Vec::new();
                for i in 0..each {
                    let r = cl
                        .apps()
                        .call(&app, method, Some(args(w, i)), None, None)
                        .await
                        .unwrap();
                    results.push(r.result);
                }
                results
            })
        })
        .collect();
    let mut all = Vec::new();
    for t in tasks {
        all.extend(t.await.unwrap());
    }
    all
}

/// Writers each add one to the same key (`slowBump`: read it, add one, write it back), their
/// runs at once: no increment is lost, since a run whose read an earlier call overwrote runs
/// again on the state its entry follows, and the counts it answered are each made once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_increments_of_one_key_lose_none() {
    let c = Cluster::start(3).await;
    let (cl, app, node, on) = kv_app(&c).await;
    let (writers, each) = (12, 8);
    let counts = call_all(
        &on,
        &app,
        writers,
        each,
        "slowBump",
        |_, _| json!({ "key": "n", "spins": 2 }),
    )
    .await;
    let total = writers * each;
    assert_eq!(
        strong_view(&cl, &app, "get", json!({ "key": "n" })).await,
        json!(total.to_string())
    );
    let mut counts: Vec<u64> = counts.iter().map(|v| v.as_u64().unwrap()).collect();
    counts.sort_unstable();
    assert_eq!(
        counts,
        (1..=total as u64).collect::<Vec<_>>(),
        "each count once"
    );
    assert!(
        node.call_runs_peak() > 1,
        "the calls' runs never ran at once: the test proves nothing"
    );
    assert!(
        node.parallel_reruns
            .load(std::sync::atomic::Ordering::Relaxed)
            > 0,
        "no run's read was overwritten: the test proves nothing"
    );
}

/// Writers on keys of their own (`set`, on keys each writer has written before, so no call
/// changes the app's count of keys) run at once and none runs again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writers_on_disjoint_keys_never_conflict() {
    let c = Cluster::start(3).await;
    let (cl, app, node, on) = kv_app(&c).await;
    let writers = 12;
    // Each writer's key exists first: a new key moves the app's count of keys, which every
    // insert reads.
    let _first = call_all(
        &on,
        &app,
        writers,
        1,
        "set",
        |w, _| json!({ "key": format!("w{w}"), "value": "0" }),
    )
    .await;
    let reruns = || {
        node.parallel_reruns
            .load(std::sync::atomic::Ordering::Relaxed)
            + node.conflicts.load(std::sync::atomic::Ordering::Relaxed)
    };
    let before = reruns();
    let _sets = call_all(
        &on,
        &app,
        writers,
        10,
        "set",
        |w, i| json!({ "key": format!("w{w}"), "value": format!("{}", i + 1) }),
    )
    .await;
    assert_eq!(reruns() - before, 0, "a call on a key of its own ran again");
    for w in 0..writers {
        assert_eq!(
            strong_view(&cl, &app, "get", json!({ "key": format!("w{w}") })).await,
            json!("10")
        );
    }
    assert!(
        node.call_runs_peak() > 1,
        "the calls' runs never ran at once: the test proves nothing"
    );
}

/// A call that makes a synchronous xcall (`bumpBoth`) among calls running at once is stopped
/// where it tries, and runs again alone, on the applied state: no xcall is made from a state
/// the app's log does not hold, and each counts once on its targets.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_that_would_make_a_sync_xcall_is_rebuilt_on_the_applied_state() {
    let c = Cluster::start(3).await;
    let (cl, app, node, on) = kv_app(&c).await;
    let mut targets = Vec::new();
    for name in ["left", "right"] {
        let bundle = cl
            .packages()
            .bundle_put(common::component("fixture-kv"))
            .await
            .map(|b| b.hash)
            .unwrap();
        targets.push(
            cl.apps()
                .create(typed(json!({ "name": name, "bundle": &bundle })))
                .await
                .map(|a| a.app_id)
                .unwrap(),
        );
    }
    let (left, right) = (targets[0].clone(), targets[1].clone());
    let (writers, each, bumps) = (8, 6, 6);
    let busy = call_all(
        &on,
        &app,
        writers,
        each,
        "slowBump",
        |w, _| json!({ "key": format!("w{w}"), "spins": 2 }),
    );
    let (l, r) = (left.clone(), right.clone());
    let both = call_all(
        &on,
        &app,
        1,
        bumps,
        "bumpBoth",
        move |_, _| json!({ "a": l, "b": r, "key": "k", "spins": 1 }),
    );
    let (_busy, both) = tokio::join!(busy, both);
    let answered: Vec<Value> = (1..=bumps).map(|n| json!([n, n])).collect();
    assert_eq!(both, answered, "each bump counted once on both targets");
    for target in [&left, &right] {
        assert_eq!(
            strong_view(&cl, target, "get", json!({ "key": "k" })).await,
            json!(bumps.to_string())
        );
    }
    assert_eq!(
        node.xcalls_ahead_of_log(),
        0,
        "a synchronous xcall was made from a state the app's log did not hold alone"
    );
    assert!(
        node.runs_stopped_ahead() > 0,
        "no xcall run was stopped beside others: the test proves nothing"
    );
    assert!(
        node.call_runs_peak() > 1,
        "the calls' runs never ran at once"
    );
}
