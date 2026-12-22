//! Runs attempted on an async worker, and run in full off it when they are cut
//! ([Runs leave the async workers](https://calimero-network.github.io/core/protocol/write-path/#runs-leave-the-async-workers)).

use calimero_node::node::Node;

use super::*;

/// Long enough that a debug build on a loaded machine cuts no attempt by its time.
const AMPLE: Duration = Duration::from_secs(30);

/// A cluster whose attempts may make host calls for `wall`, and `alice`'s app on it.
async fn kv_app(wall: Duration) -> (Cluster, Client, String) {
    let c = Cluster::start(3).await;
    for n in c.nodes.iter().flatten() {
        n.node.set_attempt_wall(wall);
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
    let [attempts, cut, _] = node.attempts();
    [node.logged_runs(), attempts, cut]
}

/// Increments in flight together, attempted on the async workers and built ahead of the log,
/// each count once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn increments_attempted_together_lose_none() {
    const CALLERS: u64 = 16;
    const EACH: u64 = 20;
    let (c, alice, app) = kv_app(AMPLE).await;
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
    let [attempts, cut, kept_ahead] = node.attempts();
    assert!(
        kept_ahead > 0,
        "no attempt was built ahead of the log: {attempts} attempts, {cut} cut"
    );
    assert_eq!(node.segment_deletes(), 0, "a run with no file deletes none");
}

/// An attempt past its fuel or its time is run again once, in full: one answer, one effect,
/// and no error of the attempt's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cut_attempt_runs_again_once_with_one_effect() {
    let (c, alice, app) = kv_app(AMPLE).await;
    let node = leader(&c, &app);

    // Past its fuel: 2,000 new keys, all light host calls.
    let before = counts(&node);
    let _filled = call(&alice, &app, "fillQuiet", json!({ "n": 2_000, "size": 8 })).await;
    assert_eq!(since(&node, before), [1, 1, 1]);
    let last = strong_view(&alice, &app, "get", json!({ "key": "quiet-1999" })).await;
    assert_eq!(last, json!("xxxxxxxx"));

    // Past its time, at its first host call.
    node.set_attempt_wall(Duration::ZERO);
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
    let (c, alice, app) = kv_app(AMPLE).await;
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
    assert_eq!(since(&node, start), [8, 4, 3]);
}

/// A call that calls two other apps is cut before either hears of it, then calls each once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_call_to_other_apps_leaves_the_worker_first_and_calls_each_once() {
    let (c, alice, source) = kv_app(AMPLE).await;
    let (a, b) = (new_app(&alice).await, new_app(&alice).await);
    let runs = || -> [u64; 3] {
        let all = c.nodes.iter().flatten().map(|n| counts(&n.node));
        all.fold([0; 3], |sum, n| [0, 1, 2].map(|i| sum[i] + n[i]))
    };
    let before = runs();
    let args = json!({ "a": a, "b": b, "key": "k", "spins": 0 });
    assert_eq!(call(&alice, &source, "bumpBoth", args).await, json!([1, 1]));
    let after = runs();
    // The source's run is cut; each target's attempt finishes.
    assert_eq!([0, 1, 2].map(|i| after[i] - before[i]), [3, 3, 1]);
}
