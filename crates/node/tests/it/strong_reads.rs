//! Strong views of one app that arrive together share one read-index round
//! ([Strong views](https://calimero-network.github.io/core/protocol/reads/)).

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::time::Instant;

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::Client;
use serde_json::json;

use crate::harness;

use harness::{kv_wasm, signed_up, typed, Cluster};

/// 32 strong views of one app, sent together through its leader and through a follower,
/// cost fewer read-index rounds than views: each joins a round begun after it arrived
/// (`Node::app_read_round`). Before, every strong view made a round of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn strong_views_sent_together_share_read_index_rounds() {
    const VIEWS: u64 = 32;
    let c = Cluster::start(3).await;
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
    let _set = alice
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
    let leader = c.app_leader(&app).expect("the app has a leader");
    let follower = (leader + 1) % 3;
    for (name, at) in [("leader", leader), ("follower", follower)] {
        let client = c.client(at);
        let _s = client.sign_in(&mut pk).await.unwrap();
        let rounds = || -> u64 {
            c.nodes
                .iter()
                .flatten()
                .map(|r| r.node.app_read_rounds.load(Ordering::SeqCst))
                .sum()
        };
        let before = rounds();
        let views = (0..VIEWS).map(|_| {
            client.apps().view(
                &app,
                "get",
                Some(json!({ "key": "k" })),
                Some(ViewsRequestConsistency::Strong),
                None,
            )
        });
        for v in futures_util::future::join_all(views).await {
            let _answer = v.unwrap();
        }
        let made = rounds() - before;
        assert!(
            made < VIEWS,
            "{VIEWS} strong views through the {name} made {made} read-index rounds"
        );
    }
}

/// Two replicas that each believe the other leads (a leadership change) forward their
/// strong views' read-index rounds to each other while each holds its own round's turn. A
/// replica that does not lead answers such a request `421` before it joins its rounds
/// (`Node::app_read_index_here`), so the views answer within `read_wait`, never after the
/// forward's timeout (`FORWARD_TIMEOUT`).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn replicas_forwarding_rounds_to_each_other_answer_within_read_wait() {
    let c = Cluster::start(3).await;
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
    let _set = alice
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
    let leader = c.app_leader(&app).expect("the app has a leader");
    let (a, b) = ((leader + 1) % 3, (leader + 2) % 3);
    let (on_a, on_b) = (c.client(a), c.client(b));
    let _s = on_a.sign_in(&mut pk).await.unwrap();
    let _s = on_b.sign_in(&mut pk).await.unwrap();
    // Each replica's first view pays for its first use (its channels, the component), not
    // timed below.
    for on in [&on_a, &on_b] {
        let _warm = strong_get(on, &app).await;
    }
    // Long enough that both rounds hold their turns before either asks the other.
    let held = Duration::from_millis(300);
    calimero_node::testing::mislead_read_rounds(&c.urls[a], Some((&c.urls[b], held)));
    calimero_node::testing::mislead_read_rounds(&c.urls[b], Some((&c.urls[a], held)));
    let app = &app;
    let timed = |name: &'static str, on: calimero_client::Client| async move {
        let started = Instant::now();
        let answer = strong_get(&on, app).await;
        (name, answer, started.elapsed())
    };
    let answers = tokio::join!(timed("a", on_a), timed("b", on_b));
    calimero_node::testing::mislead_read_rounds(&c.urls[a], None);
    calimero_node::testing::mislead_read_rounds(&c.urls[b], None);
    // `read_wait` is 2 s in the harness; the forward's timeout is 5 s.
    let bound = Duration::from_secs(2);
    for (name, answer, took) in [answers.0, answers.1] {
        assert_eq!(answer, Some(json!("v")), "replica {name}'s view");
        assert!(
            took < bound,
            "replica {name}'s strong view took {took:?}, waiting on the other replica's round"
        );
    }
}

/// The kv app's `get` of `k`, as a strong view: its result, `None` when it was refused.
async fn strong_get(on: &calimero_client::Client, app: &str) -> Option<serde_json::Value> {
    on.apps()
        .view(
            app,
            "get",
            Some(json!({ "key": "k" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .ok()
        .map(|v| v.result)
}

/// Every app group of `c` that hosts `app`, on whichever node holds it.
fn hosted_groups(
    c: &Cluster,
    app: &str,
) -> Vec<std::sync::Arc<calimero_log::Group<calimero_node::app::AppMachine>>> {
    c.nodes
        .iter()
        .flatten()
        .filter_map(|r| r.node.hosted(app))
        .collect()
}

/// `--app-read-lease auto` leases only while every node that can vote reports a `tsc` clock
/// (`Node::clocks_trusted`, asked through `internal/clock`): with one node on `kvm-clock`, no
/// app group on any node takes the lease, the two `tsc` nodes included; once that node
/// reports `tsc`, every group takes it within the next ask. Each node's clock source is set
/// by `testing::report_clock_source`, since every node here reads the same host's.
/// ([Strong views use a lease](https://calimero-network.github.io/core/protocol/reads/#strong-views-use-a-lease))
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_node_off_tsc_keeps_every_app_group_from_a_read_lease_until_it_reports_tsc() {
    const ASK_EVERY: Duration = Duration::from_millis(200);
    let c = Cluster::start_with(3, |cfg| {
        cfg.app_read_lease = None;
        let source = if cfg.node_id == 3 { "kvm-clock" } else { "tsc" };
        calimero_node::testing::report_clock_source(&cfg.public_url, Some(source));
        calimero_node::testing::ask_clock_sources_every(&cfg.public_url, ASK_EVERY);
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
    let at = Instant::now();
    while hosted_groups(&c, &app).len() < 3 {
        assert!(
            at.elapsed() < Duration::from_secs(20),
            "the app is not on every node"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Several asks and reconciles (every 500 ms at most) with node 3 on `kvm-clock`: no
    // group, on any node, ever holds the lease.
    let at = Instant::now();
    while at.elapsed() < Duration::from_secs(3) {
        let leased: Vec<bool> = hosted_groups(&c, &app)
            .iter()
            .map(|g| g.read_lease())
            .collect();
        assert!(
            leased.iter().all(|on| !on),
            "a group took the read lease while node 3 reports kvm-clock: {leased:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Node 3 now reports `tsc`: every group takes the lease within the next ask and
    // reconcile.
    calimero_node::testing::report_clock_source(&c.urls[2], Some("tsc"));
    let at = Instant::now();
    loop {
        let leased: Vec<bool> = hosted_groups(&c, &app)
            .iter()
            .map(|g| g.read_lease())
            .collect();
        if leased.iter().all(|on| *on) {
            break;
        }
        assert!(
            at.elapsed() < ASK_EVERY + Duration::from_secs(3),
            "every node reports tsc, yet not every group leases: {leased:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// What a node's metrics, read by its client `ops`, say of the read lease: `(allowed, on, blocked series)`.
async fn lease_metrics(ops: Client) -> (String, String, Vec<String>) {
    ops.use_api_key("ops-secret").await;
    let text = ops.ops().metrics().await.unwrap();
    let value = |name: &str| {
        let line = text.lines().find_map(|l| l.strip_prefix(name));
        line.unwrap_or_else(|| panic!("no `{name}` in\n{text}"))
            .trim()
            .to_owned()
    };
    let blocked = text
        .lines()
        .filter_map(|l| l.strip_prefix("calimero_read_lease_blocked"))
        .map(str::to_owned)
        .collect();
    (
        value("calimero_read_lease_allowed "),
        value("calimero_read_lease_on "),
        blocked,
    )
}

/// Waits until the nodes `nodes` of a cluster all report `on` and exactly `blocked`; `client`
/// makes a client of one.
async fn lease_settles(
    client: impl Fn(usize) -> Client,
    nodes: &[usize],
    on: &str,
    blocked: &[&str],
) {
    let blocked: Vec<String> = blocked.iter().map(|b| (*b).to_owned()).collect();
    for i in nodes {
        harness::poll::settles(
            harness::poll::EVENTUALLY,
            &format!("node {}'s read lease metrics", i + 1),
            ("1".to_owned(), on.to_owned(), blocked.clone()),
            || lease_metrics(client(*i)),
        )
        .await;
    }
}

/// Three nodes on `auto` that report `tsc`, each asked again every 200 ms.
async fn tsc_cluster() -> crate::common::Cluster {
    crate::common::Cluster::start_with(3, |cfg| {
        cfg.app_read_lease = None;
        calimero_node::testing::report_clock_source(&cfg.public_url, Some("tsc"));
        calimero_node::testing::ask_clock_sources_every(
            &cfg.public_url,
            Duration::from_millis(200),
        );
    })
    .await
}

#[derive(Clone, Default)]
struct Logged(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logged {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Logged {
    /// The lines about the read lease logged since the last call that hold `piece`, counted.
    fn take(&self, piece: &str) -> usize {
        let bytes = std::mem::take(&mut *self.0.lock().unwrap());
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .filter(|l| l.contains("app groups' read lease is") && l.contains(piece))
            .count()
    }
}

/// A runtime whose threads log to the returned buffer, so other tests' nodes do not.
fn logging_runtime() -> (tokio::runtime::Runtime, Logged) {
    let logged = Logged::default();
    let out = logged.clone();
    let log: tracing::Dispatch = tracing_subscriber::fmt()
        .with_writer(move || out.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .finish()
        .into();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(8)
        .enable_all()
        .on_thread_start(move || std::mem::forget(tracing::dispatcher::set_default(&log)))
        .build()
        .unwrap();
    (runtime, logged)
}

/// Each change of the `auto` lease is on every node's metrics with the node that caused it
/// (one on another clock source, one that does not answer), and is one log line per node.
#[test]
fn each_change_of_the_read_lease_names_its_node_in_the_metrics_and_one_log_line() {
    const ASK_EVERY: Duration = Duration::from_millis(200);
    // Several passes (every 500 ms at most): a line per pass would show.
    const PASSES: Duration = Duration::from_secs(2);
    const OTHER: &str = "{peer=\"3\",reason=\"other_clock_source\"} 1";
    const SILENT: &str = "{peer=\"3\",reason=\"no_answer\"} 1";
    let (runtime, logged) = logging_runtime();
    runtime.block_on(async {
        // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it counts the lines of three nodes.
        let mut c = Cluster::start_dense_with(3, |cfg| {
            cfg.app_read_lease = None;
            calimero_node::testing::report_clock_source(&cfg.public_url, Some("tsc"));
            calimero_node::testing::ask_clock_sources_every(&cfg.public_url, ASK_EVERY);
        })
        .await;
        lease_settles(|i| c.client(i), &[0, 1, 2], "1", &[]).await;
        let _start = logged.take("");

        calimero_node::testing::report_clock_source(&c.urls[2], Some("kvm-clock"));
        lease_settles(|i| c.client(i), &[0, 1, 2], "0", &[OTHER]).await;
        tokio::time::sleep(PASSES).await;
        assert_eq!(logged.take("is off"), 3);

        calimero_node::testing::report_clock_source(&c.urls[2], Some("tsc"));
        lease_settles(|i| c.client(i), &[0, 1, 2], "1", &[]).await;
        tokio::time::sleep(PASSES).await;
        assert_eq!(logged.take("was_blocked_by=[3]"), 3);

        c.stop(2).await;
        lease_settles(|i| c.client(i), &[0, 1], "0", &[SILENT]).await;
        tokio::time::sleep(PASSES).await;
        assert_eq!(logged.take("blocked_by={3: \"no_answer\"}"), 2);
    });
}

/// The registered nodes a voter can be among decide the `auto` lease: a job node does not, a
/// replica node on another clock source does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_job_node_keeps_no_read_lease_off_and_a_replica_node_does() {
    let c = tsc_cluster().await;
    let job = c.start_job_node(4, |_| {}).await;
    c.register_job_node(4, &job.url).await;
    // Several passes (every 500 ms at most): each node judged the fleet with the job node.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!((c.nodes.iter().flatten()).all(|r| r.node.sys(|s| s.job_nodes().count() == 1)));
    lease_settles(|i| c.client(i), &[0, 1, 2], "1", &[]).await;

    calimero_node::testing::report_clock_source(&c.urls[2], Some("kvm-clock"));
    let own = "{peer=\"3\",reason=\"other_clock_source\"} 1";
    lease_settles(|i| c.client(i), &[0, 1, 2], "0", &[own]).await;
}

/// A lease the operator switched off is told from one a node's clock keeps off, and one
/// switched on is on whatever the clocks: neither names a node or logs a change.
#[test]
fn a_read_lease_set_by_the_operator_blames_no_node() {
    let (runtime, logged) = logging_runtime();
    runtime.block_on(async {
        // Dense, never sparse (`CALIMERO_TEST_SPARSE`): each node has its own setting.
        let c = Cluster::start_dense_with(3, |cfg| {
            cfg.app_read_lease = match cfg.node_id {
                1 => Some(false),
                2 => Some(true),
                _ => None,
            };
            let source = if cfg.node_id == 3 { "kvm-clock" } else { "tsc" };
            calimero_node::testing::report_clock_source(&cfg.public_url, Some(source));
            calimero_node::testing::ask_clock_sources_every(&cfg.public_url, Duration::ZERO);
        })
        .await;
        let own = "{peer=\"3\",reason=\"other_clock_source\"} 1";
        lease_settles(|i| c.client(i), &[2], "0", &[own]).await;
        let set = |on: &str| (on.to_owned(), on.to_owned(), Vec::new());
        assert_eq!(lease_metrics(c.client(0)).await, set("0"));
        assert_eq!(lease_metrics(c.client(1)).await, set("1"));
        assert_eq!(logged.take(""), 1, "only node 3, on auto, logs");
    });
}
