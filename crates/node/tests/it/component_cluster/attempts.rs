//! Runs attempted on an async worker, and run in full off it when they are cut
//! ([Runs leave the async workers](https://calimero-network.github.io/core/protocol/write-path/#runs-leave-the-async-workers)).

use calimero_node::node::{AttemptLimits, Node};

use super::*;

/// Long enough that a debug build on a loaded machine cuts no attempt by its time.
const AMPLE: Duration = Duration::from_secs(30);

/// Attempts that only their fuel cuts, or a host call that is heavy or waits.
fn untimed() -> AttemptLimits {
    AttemptLimits {
        host_calls: AMPLE,
        clock: AMPLE,
        long: AMPLE,
        ..AttemptLimits::default()
    }
}

/// Attempts cut at their first host call.
fn no_host_calls() -> AttemptLimits {
    AttemptLimits {
        host_calls: Duration::ZERO,
        ..untimed()
    }
}

/// A cluster whose attempts are capped by `limits`, and `alice`'s app on it.
async fn kv_app(limits: AttemptLimits) -> (Cluster, Client, String) {
    let c = Cluster::start(3).await;
    for n in c.nodes.iter().flatten() {
        n.node.set_attempt_limits(limits);
    }
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let app = new_app(&alice).await;
    (c, alice, app)
}

async fn new_app(alice: &Client) -> String {
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .unwrap()
        .app_id;
    // Its bundle is prepared and its group led once a call answered.
    let _warm = call(alice, &app, "set", json!({ "key": "warm", "value": "1" })).await;
    app
}

async fn call(alice: &Client, app: &str, method: &str, args: Value) -> Value {
    alice
        .apps()
        .call(app, method, Some(args), None, None, None)
        .await
        .unwrap()
        .result
}

fn leader(c: &Cluster, app: &str) -> Arc<Node> {
    let i = c.app_leader(app).expect("a leader");
    Arc::clone(&c.nodes[i].as_ref().unwrap().node)
}

/// What `node` has done since: `[runs, attempts, cut]`.
fn since(node: &Node, before: [u64; 3]) -> [u64; 3] {
    let now = counts(node);
    [0, 1, 2].map(|i| now[i] - before[i])
}

fn counts(node: &Node) -> [u64; 3] {
    let [attempts, cut, ..] = node.attempts();
    [node.logged_runs(), attempts, cut]
}

fn counts_of_all(c: &Cluster) -> [u64; 3] {
    let all = c.nodes.iter().flatten().map(|n| counts(&n.node));
    all.fold([0; 3], |sum, n| [0, 1, 2].map(|i| sum[i] + n[i]))
}

/// Increments in flight together, attempted on the async workers and built ahead of the log,
/// each count once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn increments_attempted_together_lose_none() {
    const CALLERS: u64 = 16;
    const EACH: u64 = 20;
    let (c, alice, app) = kv_app(untimed()).await;
    let caller = || async {
        let mut counts = Vec::new();
        for _ in 0..EACH {
            let args = json!({ "key": "k", "spins": 0 });
            counts.push(call(&alice, &app, "slowBump", args).await.as_u64().unwrap());
        }
        counts
    };
    let all = futures_util::future::join_all((0..CALLERS).map(|_| caller())).await;
    let mut counts: Vec<u64> = all.into_iter().flatten().collect();
    counts.sort_unstable();
    assert_eq!(counts, (1..=CALLERS * EACH).collect::<Vec<_>>());
    let node = leader(&c, &app);
    let [attempts, cut, kept_ahead, _] = node.attempts();
    assert!(
        kept_ahead > 0,
        "no attempt was built ahead of the log: {attempts} attempts, {cut} cut"
    );
    assert_eq!(node.segment_deletes(), 0, "a run with no file deletes none");
    // Each on the node that led when it was made.
    let built: u64 = (c.nodes.iter().flatten())
        .filter_map(|n| n.node.hosted(&app))
        .map(|g| g.read_local(|m, _| m.built_applied.load(std::sync::atomic::Ordering::Relaxed)))
        .sum();
    assert!(
        built >= CALLERS * EACH,
        "leaders decoded their own calls again: {built} of {} applied as built",
        CALLERS * EACH
    );
}

/// An attempt past its fuel or its time is run again once, in full: one answer, one effect,
/// and no error of the attempt's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cut_attempt_runs_again_once_with_one_effect() {
    let (c, alice, app) = kv_app(untimed()).await;
    let node = leader(&c, &app);

    // Past its fuel: 2,000 new keys, all light host calls.
    let before = counts(&node);
    let _filled = call(&alice, &app, "fillQuiet", json!({ "n": 2_000, "size": 8 })).await;
    assert_eq!(since(&node, before), [1, 1, 1]);
    assert_eq!(node.last_cut()["kind"], "OutOfFuel");
    let last = strong_view(&alice, &app, "get", json!({ "key": "quiet-1999" })).await;
    assert_eq!(last, json!("xxxxxxxx"));

    // Past its time, at its first host call.
    node.set_attempt_limits(no_host_calls());
    let before = counts(&node);
    let args = json!({ "key": "k", "spins": 0 });
    assert_eq!(call(&alice, &app, "slowBump", args).await, json!(1));
    assert_eq!(since(&node, before), [1, 1, 1]);
    let k = strong_view(&alice, &app, "get", json!({ "key": "k" })).await;
    assert_eq!(k, json!("1"));
}

/// A call to the host that costs far more than its fuel (1 MiB of random bytes) cuts the
/// attempt whatever time it has left; a method cut before goes straight off the workers for
/// one run, then two, between its attempts, and holds back no other method's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_heavy_method_is_cut_early_then_seldom_attempted() {
    let (c, alice, app) = kv_app(untimed()).await;
    let node = leader(&c, &app);
    let start = counts(&node);
    let mut cut = Vec::new();
    for n in 1..=7 {
        let before = counts(&node);
        let args = json!({ "key": "k", "spins": 1 });
        assert_eq!(call(&alice, &app, "slowBump", args).await, json!(n));
        let [runs, attempts, cuts] = since(&node, before);
        assert_eq!((runs, attempts), (1, cuts), "every attempt of it is cut");
        cut.push(cuts);
    }
    assert_eq!(cut, [1, 0, 1, 0, 0, 1, 0]);
    let _set = call(&alice, &app, "set", json!({ "key": "a", "value": "b" })).await;
    assert_eq!(since(&node, start), [8, 4, 3], "{}", node.last_cut());

    assert!(node.remembers_cuts_of(&app));
    let _gone = alice.apps().delete(&app).await.unwrap();
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the node forgets the app's cuts",
        || !node.remembers_cuts_of(&app),
    )
    .await;
}

/// A call that calls two other apps is cut before either hears of it, then calls each once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_call_to_other_apps_leaves_the_worker_first_and_calls_each_once() {
    let (c, alice, source) = kv_app(untimed()).await;
    let (a, b) = (new_app(&alice).await, new_app(&alice).await);
    let before = counts_of_all(&c);
    let args = json!({ "a": a, "b": b, "key": "k", "spins": 0 });
    assert_eq!(call(&alice, &source, "bumpBoth", args).await, json!([1, 1]));
    let after = counts_of_all(&c);
    // The source's run is cut; each target's attempt finishes.
    assert_eq!([0, 1, 2].map(|i| after[i] - before[i]), [3, 3, 1]);
}

/// An attempt that finishes but held its worker too long is kept, and its method's next run
/// goes straight off the workers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attempt_that_finished_late_is_kept_and_its_method_then_skips_one() {
    let (c, alice, app) = kv_app(untimed()).await;
    let node = leader(&c, &app);
    let light = async || {
        let before = counts(&node);
        let _at = call(&alice, &app, "stamp", json!({})).await;
        since(&node, before)
    };
    assert_eq!(light().await, [1, 1, 0]);
    assert_eq!(
        light().await,
        [1, 1, 0],
        "in time, it is attempted each run"
    );
    node.set_attempt_limits(AttemptLimits {
        long: Duration::ZERO,
        ..untimed()
    });
    assert_eq!(light().await, [1, 1, 0], "kept, though late");
    assert_eq!(light().await, [1, 0, 0]);
}

/// Guest code that takes long for its fuel is stopped by the attempt's clock, and the run made
/// in full.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_attempt_past_its_clock_runs_again_in_full() {
    let (c, alice, app) = kv_app(AttemptLimits {
        // Room for a loop many times longer than the clock.
        fuel: 1_000_000_000,
        clock: AttemptLimits::default().clock,
        ..untimed()
    })
    .await;
    let node = leader(&c, &app);
    let before = counts(&node);
    let answer = call(&alice, &app, "linger", json!({ "times": 10_000_000 })).await;
    assert_eq!(answer, json!(10_000_000));
    assert_eq!(since(&node, before), [1, 1, 1]);
    let cut = node.last_cut();
    assert_eq!(cut["kind"], "Timeout", "{cut}");
}

/// A run that traps by its own fault is attempted, made once more in full, and answers the
/// full run's trap; another app's first run of the method is still attempted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_that_traps_answers_the_full_runs_trap() {
    let (c, alice, _app) = kv_app(untimed()).await;
    for (how, kind) in [
        ("memory", "OutOfMemory"),
        ("stack", "StackOverflow"),
        ("panic", "Fault"),
    ] {
        let app = new_app(&alice).await;
        let node = leader(&c, &app);
        let before = counts(&node);
        let refused = alice
            .apps()
            .call(&app, "trap", Some(json!({ "how": how })), None, None, None)
            .await
            .unwrap_err();
        assert_eq!(refused.details().unwrap()["kind"], kind, "{how}: {refused}");
        assert_eq!(since(&node, before), [1, 1, 1], "{how}");
    }
}

/// Calls that call other apps, attempted ahead of the log and cut there, reach each other app
/// once a call.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn calls_to_other_apps_attempted_ahead_of_the_log_call_each_once() {
    const TOGETHER: u64 = 4;
    let (c, alice, source) = kv_app(untimed()).await;
    let (a, b) = (new_app(&alice).await, new_app(&alice).await);
    let node = leader(&c, &source);
    let mut counts = Vec::new();
    let before = node.attempts()[3];
    // Whether an attempt is built ahead is a race, which light calls beside it make likely.
    for round in 0..40 {
        // Else the runs a cut sends straight off double, and few rounds attempt any.
        node.forget_cuts();
        let light = (0..TOGETHER).map(|_| {
            let args = json!({ "key": "light", "spins": 0 });
            call(&alice, &source, "slowBump", args)
        });
        let both = (0..TOGETHER).map(|_| {
            let args = json!({ "a": a, "b": b, "key": "k", "spins": 0 });
            call(&alice, &source, "bumpBoth", args)
        });
        let (_light, both) = tokio::join!(
            futures_util::future::join_all(light),
            futures_util::future::join_all(both)
        );
        counts.extend(both);
        if round > 2 && node.attempts()[3] > before {
            break;
        }
    }
    assert!(node.attempts()[3] > before, "no attempt ahead was cut");
    for side in 0..2 {
        let mut counted: Vec<u64> = counts.iter().map(|c| c[side].as_u64().unwrap()).collect();
        counted.sort_unstable();
        assert_eq!(counted, (1..=counts.len() as u64).collect::<Vec<_>>());
    }
}

/// An `init` and a timer tick that are cut run again in full, once each.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cut_init_and_a_cut_tick_take_effect_once() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[13; 32]);
    let (c, alice, _app) = kv_app(no_host_calls()).await;
    let uses = json!({
        "kv": { "package": "com.calimero.unit-kv", "range": "^0.1", "version": "0.1.0" },
    });
    for (package, uses) in [
        ("com.calimero.unit-kv", Value::Null),
        ("com.calimero.unit-notes", uses),
    ] {
        let mpk = mpk_using(package, "0.1.0", &kv_wasm(), &publisher, &[], uses);
        let _ok = alice.packages().upload(mpk, None).await.unwrap();
    }
    let before = counts_of_all(&c);
    let done = || {
        let after = counts_of_all(&c);
        [0, 1, 2].map(|i| after[i] - before[i])
    };
    let body = json!({ "name": "notes", "package": "com.calimero.unit-notes" });
    let made = alice.apps().create(typed(body)).await.map(wire).unwrap();
    // Told the id of the app it uses, this `init` writes it; the other's calls no host.
    assert_eq!(done(), [2, 2, 1]);
    let app = made["appId"].as_str().unwrap();
    let links = strong_view(&alice, app, "links", json!({})).await;
    assert_eq!(links, made["links"]);

    // `kv_app`'s app and these two each have the timer.
    c.advance_all(HOUR);
    assert_eq!(beats_reach(&alice, app, 1, 10).await.len(), 1);
    let [runs, attempts, cut] = done();
    assert!(runs > 2 && attempts > 2 && cut > 1, "the tick was not cut");
}
