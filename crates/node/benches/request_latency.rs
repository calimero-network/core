//! One client, one request at a time: the latency of each kind of request, so
//! a fixed cost every request pays (a round to another node, a timer) shows on
//! its own rather than hidden under load. Through a cluster in this process
//! (the real node, sealed channels, mock attestation, the kv fixture), or a
//! real one with `--urls`.
//!
//! Kinds, each `--n` times after a warm-up, p50 / p90 / p99:
//!
//! - `me`: `GET /auth/me`, a credentialed request that runs no app;
//! - `view stale` and `view strong`: the kv app's `get`;
//! - `call`: the kv app's `set`, a logged write;
//! - each of the app requests sent to the app's leader node, to a follower, and to a follower
//!   by a client that follows the leader it names (`Client::follow_leaders`);
//! - then writes under concurrency: `--clients` (default `1,4,16`) writers,
//!   each calling `set` back to back for `--secs` (default 5) on the leader.
//!
//! ```text
//! cargo bench -p calimero-node --bench request_latency -- [--read-load | --heavy-load [--linger-times N] [--attempt-fuel N] | --metrics-load --apps 1000 | --follower-load] [--nodes 3] [--n 300] \
//!     [--sys-read-lease-ms 0] [--clients 1,4,16] [--secs 5] [--urls URL,URL,...] [--allow-mock] \
//!     [--out FILE.json]
//! ```

#![allow(
    clippy::unwrap_used,
    reason = "a bench's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::{Client, Policy, Session};
use calimero_identity::testing::SoftAuthenticator;
use futures_util::StreamExt as _;
use serde_json::{json, Value};

#[path = "../tests/harness/cluster.rs"]
#[allow(
    dead_code,
    reason = "shared with tests/it/cluster.rs, which uses the parts this bench does not"
)]
mod harness;

use harness::{kv_wasm, signed_up, typed, wire, Cluster, ORIGIN};

const CLIENT_THREADS: &str = "bench-client"; // at most 15 bytes, as the kernel keeps them
const APPS_PER_OWNER: usize = 100; // `Quotas::max_apps_per_account`
const SCRAPE_EVERY: Duration = Duration::from_secs(15);
const HEAVY_FUEL: u64 = 20_000_000; // twice what an attempt may use
const HEAVY_ONE_IN: usize = 10; // calls of a method whose cost changes
const HOST_CALLS: u32 = 100; // of a heavy run that makes some
const HOLD: Duration = Duration::from_millis(3); // under the 4 ms that count as cut
const LIGHT_WRITERS: usize = 4;
const OTHER_APPS: usize = 4; // a worker each on a 4-vCPU runner
const ME_EVERY: Duration = Duration::from_millis(5);

/// What a node without attempts answers; where it has them, its own methods come first.
trait NoAttempts {
    fn attempts(&self) -> [u64; 4] {
        [0; 4]
    }
    fn set_attempt_limits(&self, _limits: AttemptLimits) {}
}
impl NoAttempts for calimero_node::Node {}

#[derive(Default)]
struct AttemptLimits {
    fuel: u64,
}

fn cap_attempts(node: &calimero_node::Node, fuel: u64) {
    #[allow(
        unused_imports,
        reason = "a node without attempts has no `AttemptLimits`"
    )]
    use calimero_node::node::*;
    node.set_attempt_limits(AttemptLimits {
        fuel,
        ..Default::default()
    });
}

fn process_cpu() -> f64 {
    // SAFETY: getrusage writes only the struct it is handed.
    let mut u: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    let _ = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) };
    let t = |v: libc::timeval| v.tv_sec as f64 + v.tv_usec as f64 / 1e6;
    t(u.ru_utime) + t(u.ru_stime)
}

/// CPU seconds of the threads named [`CLIENT_THREADS`].
fn client_cpu() -> f64 {
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return 0.0;
    };
    let nanos = |t: std::fs::DirEntry| -> Option<u64> {
        let name = std::fs::read_to_string(t.path().join("comm")).ok()?;
        if !name.starts_with(CLIENT_THREADS) {
            return None;
        }
        let stat = std::fs::read_to_string(t.path().join("schedstat")).ok()?;
        stat.split_whitespace().next()?.parse().ok()
    };
    tasks.flatten().filter_map(nanos).sum::<u64>() as f64 / 1e9
}

/// CPU seconds so far of everything but the clients on threads of their own.
fn node_cpu() -> f64 {
    process_cpu() - client_cpu()
}

fn pct(sorted: &[Duration], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[i.min(sorted.len() - 1)].as_secs_f64() * 1e3
}

/// Time `n` runs of `f` after `n / 10` unmeasured ones.
async fn timed<F, Fut>(name: &str, n: usize, mut f: F) -> Value
where
    F: FnMut(usize) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for i in 0..n / 10 {
        let _ = f(i).await;
    }
    let mut times = Vec::with_capacity(n);
    let mut errors = 0;
    for i in 0..n {
        let t = Instant::now();
        let ok = f(i).await;
        if ok {
            times.push(t.elapsed());
        } else {
            errors += 1;
        }
    }
    times.sort();
    let row = json!({
        "kind": name,
        "p50Ms": pct(&times, 0.5),
        "p90Ms": pct(&times, 0.9),
        "p99Ms": pct(&times, 0.99),
        "errors": errors,
    });
    println!(
        "| {name} | {:.2} | {:.2} | {:.2} | {errors} |",
        pct(&times, 0.5),
        pct(&times, 0.9),
        pct(&times, 0.99)
    );
    row
}

async fn set(c: &Client, app: &str, key: String) -> bool {
    called(c, app, "set", json!({ "key": key, "value": "v" })).await
}

async fn called(c: &Client, app: &str, method: &str, args: Value) -> bool {
    c.apps()
        .call(app, method, Some(args), None, None, None)
        .await
        .is_ok()
}

/// What each client of a [`Load`] repeats.
#[derive(Clone)]
enum Op {
    Set,
    Get(ViewsRequestConsistency),
    /// `work`, heavy on one call in `one_in` and as light as `set` on the others.
    Work {
        rounds: u32,
        every: u32,
        one_in: usize,
    },
    Linger(u32),
}

impl Op {
    /// The client's `turn`th run, which writes or reads `key`.
    async fn run(&self, c: &Client, app: &str, key: String, turn: usize) -> bool {
        match self {
            Self::Work {
                rounds,
                every,
                one_in,
            } => {
                let rounds = if turn % one_in == 0 { *rounds } else { 0 };
                let args = json!({ "key": key, "rounds": rounds, "every": every });
                called(c, app, "work", args).await
            }
            Self::Linger(times) => called(c, app, "linger", json!({ "times": times })).await,
            Self::Set => set(c, app, key).await,
            Self::Get(consistency) => {
                let args = json!({ "key": "k" });
                (c.apps())
                    .view(app, "get", Some(args), Some(consistency.clone()), None)
                    .await
                    .is_ok()
            }
        }
    }
}

/// Clients repeating one request back to back until stopped.
struct Load {
    stop: Arc<std::sync::atomic::AtomicBool>,
    workers: Vec<tokio::task::JoinHandle<(Vec<Duration>, usize)>>,
    started: Instant,
    cpu: f64,
}

impl Load {
    fn start(clients: Vec<Client>, app: &str, op: &Op) -> Self {
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (started, cpu) = (Instant::now(), node_cpu());
        let workers = clients
            .into_iter()
            .enumerate()
            .map(|(w, c)| {
                let (app, stop, op) = (app.to_owned(), Arc::clone(&stop), op.clone());
                tokio::spawn(async move {
                    let (mut times, mut errors, mut i) = (Vec::new(), 0, 0_u64);
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        i += 1;
                        let t = Instant::now();
                        if op
                            .run(&c, &app, format!("w{w}-{}", i % 64), w + i as usize)
                            .await
                        {
                            times.push(t.elapsed());
                        } else {
                            errors += 1;
                        }
                    }
                    (times, errors)
                })
            })
            .collect();
        Self {
            stop,
            workers,
            started,
            cpu,
        }
    }

    async fn stop(self) -> Value {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let measured = self.started.elapsed().as_secs_f64();
        let cpu = node_cpu() - self.cpu;
        let writers = self.workers.len();
        let (mut all, mut errors) = (Vec::new(), 0);
        for w in self.workers {
            let (t, e) = w.await.unwrap();
            all.extend(t);
            errors += e;
        }
        all.sort();
        json!({
            "writers": writers,
            "calls": all.len(),
            "callsPerSecond": all.len() as f64 / measured,
            "p50Ms": pct(&all, 0.5),
            "p99Ms": pct(&all, 0.99),
            "cpuUsPerCall": cpu * 1e6 / all.len().max(1) as f64,
            "errors": errors,
        })
    }
}

/// `n` clients of `session` on the node at `url`, each with its sealed channel open.
async fn connected(url: &str, session: &Session, n: usize) -> Vec<Client> {
    let policy = Policy {
        allow_mock: true,
        ..Policy::default()
    };
    let mut clients = Vec::new();
    for _ in 0..n {
        let c = Client::connect(url, policy.clone()).unwrap();
        c.use_session(session.clone()).await;
        let _me = c.auth().me().await.unwrap();
        clients.push(c);
    }
    clients
}

/// Stale, then strong reads of one key on the node at `url`, from 1, 16 and 64 clients.
async fn read_load(url: String, session: Session, app: String, secs: Duration) -> Vec<Value> {
    let mut rows = Vec::new();
    for (kind, consistency) in [
        ("stale", ViewsRequestConsistency::Stale),
        ("strong", ViewsRequestConsistency::Strong),
    ] {
        for n in [1, 16, 64] {
            let clients = connected(&url, &session, n).await;
            let load = Load::start(clients, &app, &Op::Get(consistency.clone()));
            tokio::time::sleep(secs).await;
            let mut row = load.stop().await;
            row["kind"] = json!(kind);
            rows.push(row);
        }
    }
    rows
}

/// `n` runs of `f`, one after another: their latency, and the nodes' CPU a run took beyond
/// what they use when idle.
async fn costed<F, Fut>(name: &str, n: usize, mut f: F) -> Value
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let (at, cpu) = (Instant::now(), node_cpu());
    tokio::time::sleep(Duration::from_secs(5)).await;
    let idle = (node_cpu() - cpu) / at.elapsed().as_secs_f64();
    for _ in 0..3 {
        assert!(f().await, "{name}");
    }
    let (at, cpu) = (Instant::now(), node_cpu());
    let (mut times, mut errors) = (Vec::new(), 0);
    for _ in 0..n {
        let t = Instant::now();
        if f().await {
            times.push(t.elapsed());
        } else {
            errors += 1;
        }
    }
    let spent = node_cpu() - cpu - idle * at.elapsed().as_secs_f64();
    times.sort();
    json!({
        "kind": name,
        "p50Ms": pct(&times, 0.5),
        "p99Ms": pct(&times, 0.99),
        "cpuMs": spent * 1e3 / n as f64,
        "idleCores": idle,
        "errors": errors,
    })
}

async fn scrape(http: &reqwest::Client, url: &str) -> Option<usize> {
    let answer = http.get(url).send().await.ok()?.error_for_status().ok()?;
    Some(answer.bytes().await.ok()?.len())
}

/// Apps beside the first until the cluster has `apps`, each with one key written.
async fn more_apps(c: &Cluster, apps: usize) {
    for (o, n) in (1..apps)
        .collect::<Vec<_>>()
        .chunks(APPS_PER_OWNER)
        .map(<[usize]>::len)
        .enumerate()
    {
        let (owner, _pk) = signed_up(c, 0, &format!("owner{o}")).await;
        let org = owner.orgs().create("Bench", None, None).await.unwrap();
        let org = wire(org)["orgId"].as_str().unwrap().to_owned();
        let bundle = owner.packages().bundle_put(kv_wasm()).await.unwrap().hash;
        futures_util::stream::iter(0..n)
            .for_each_concurrent(8, |i| {
                let body = json!({ "name": format!("kv{i}"), "bundle": bundle, "org": org });
                let owner = &owner;
                async move {
                    let app = owner.apps().create(typed(body)).await.unwrap().app_id;
                    assert!(set(owner, &app, "k".to_owned()).await, "app {i} of {o}");
                }
            })
            .await;
    }
}

/// What a scrape and a usage sample cost with `apps` apps, then 16 writers with no scrape and
/// with one every [`SCRAPE_EVERY`].
async fn metrics_load(
    node: Arc<calimero_node::Node>,
    metrics: String,
    api: String,
    session: Session,
    app: String,
    (scrapes, secs): (usize, Duration),
) -> Value {
    let sample = || {
        let node = Arc::clone(&node);
        async move {
            tokio::task::spawn_blocking(move || {
                // On a thread of the clients' runtime, so its CPU is reported apart.
                let (at, cpu) = (Instant::now(), client_cpu());
                node.sample_usage();
                (at.elapsed(), client_cpu() - cpu)
            })
            .await
            .unwrap()
        }
    };
    let http = reqwest::Client::new();
    let _first = sample().await;
    let bytes = scrape(&http, &metrics).await.unwrap();
    let scraped = costed("scrape", scrapes, || async {
        scrape(&http, &metrics).await.is_some()
    })
    .await;
    let (mut times, mut cpu) = (Vec::new(), 0.0);
    for _ in 0..10 {
        let (took, spent) = sample().await;
        times.push(took);
        cpu += spent;
    }
    times.sort();
    let mut writes = Vec::new();
    for scraping in [false, true] {
        let clients = connected(&api, &session, 16).await;
        let load = Load::start(clients, &app, &Op::Set);
        let end = Instant::now() + secs;
        while Instant::now() < end {
            if scraping {
                assert!(scrape(&http, &metrics).await.is_some());
            }
            let next = (Instant::now() + SCRAPE_EVERY).min(end);
            tokio::time::sleep_until(next.into()).await;
        }
        let mut row = load.stop().await;
        row["scraping"] = json!(scraping);
        writes.push(row);
    }
    json!({
        "bytes": bytes,
        "scrape": scraped,
        "sample": {
            "p50Ms": pct(&times, 0.5),
            "p99Ms": pct(&times, 0.99),
            "cpuMs": cpu * 1e3 / times.len() as f64,
            "errors": 0,
        },
        "writes": writes,
    })
}

/// The value of `app`'s row of the metric `name` in the scrape at `url`.
async fn metric(http: &reqwest::Client, url: &str, name: &str, app: &str) -> f64 {
    let page = http.get(url).send().await.unwrap().text().await.unwrap();
    let app = format!("app=\"{app}\"");
    page.lines()
        .filter(|l| l.starts_with(name) && l.contains(&app) && !l.contains("kind=\"view\""))
        .filter_map(|l| l.rsplit(' ').next()?.parse::<f64>().ok())
        .sum()
}

/// What the heavy load runs on: the cluster's nodes, and an owner's app with others beside it.
struct Heavy {
    nodes: Vec<(Arc<calimero_node::Node>, String, String)>, // with its API's and metrics' URLs
    session: Session,
    app: String,
    others: Vec<String>,
    linger: Option<u32>,
    secs: Duration,
}

impl Heavy {
    fn leader(&self, app: &str) -> usize {
        (0..100)
            .find_map(|_| {
                let leads =
                    |n: &calimero_node::Node| n.hosted(app).is_some_and(|g| g.status().is_leader);
                let found = self.nodes.iter().position(|(n, _, _)| leads(n));
                if found.is_none() {
                    std::thread::sleep(Duration::from_millis(100));
                }
                found
            })
            .expect("the app has a leader")
    }

    async fn on_leader(&self, app: &str, n: usize) -> Vec<Client> {
        connected(&self.nodes[self.leader(app)].1, &self.session, n).await
    }

    /// Runs `op` `n` times, one after another: the WASM CPU of a run in ms, and its call units.
    async fn cost(&self, op: &Op, n: usize) -> (f64, f64) {
        let leader = self.leader(&self.app);
        let (http, c) = (reqwest::Client::new(), self.on_leader(&self.app, 1).await);
        let read = || async {
            let of = |name| metric(&http, &self.nodes[leader].2, name, &self.app);
            (
                of("calimero_app_wasm_cpu_seconds_total").await,
                of("calimero_app_call_units_total").await,
            )
        };
        let before = read().await;
        for _ in 0..n {
            assert!(op.run(&c[0], &self.app, "k".to_owned(), 0).await);
        }
        let after = read().await;
        assert_eq!(self.leader(&self.app), leader, "the leader moved");
        let of = |b: f64, a: f64| (a - b) / n as f64;
        (of(before.0, after.0) * 1e3, of(before.1, after.1))
    }

    /// How many attempts the nodes made so far, and how many of them were cut.
    fn attempts(&self) -> [u64; 2] {
        self.nodes.iter().fold([0; 2], |[made, cut], (n, _, _)| {
            let of = n.attempts();
            [made + of[0], cut + of[1]]
        })
    }

    /// Adds to `row` what happened since `before`.
    fn note(&self, row: &mut Value, before: [u64; 2], leader: usize) {
        let now = self.attempts();
        row["attempts"] = json!(now[0] - before[0]);
        row["cut"] = json!(now[1] - before[1]);
        row["leaderMoved"] = json!(u8::from(self.leader(&self.app) != leader));
    }

    /// `writers` clients on the app's leader, repeating `op`.
    async fn alone(&self, kind: &str, op: &Op, writers: usize) -> Value {
        let (leader, before) = (self.leader(&self.app), self.attempts());
        let load = Load::start(self.on_leader(&self.app, writers).await, &self.app, op);
        tokio::time::sleep(self.secs).await;
        let mut row = load.stop().await;
        row["kind"] = json!(kind);
        self.note(&mut row, before, leader);
        row
    }

    /// Light writers of the app and one caller of `me` on its leader, while one client in each
    /// of the first `apps` other apps repeats `op`.
    async fn beside(&self, kind: &str, op: &Op, apps: usize) -> Value {
        let (leader, before) = (self.leader(&self.app), self.attempts());
        let mut heavy = Vec::new();
        for app in &self.others[..apps] {
            heavy.push(Load::start(self.on_leader(app, 1).await, app, op));
        }
        let me = self.on_leader(&self.app, 1).await.remove(0);
        tokio::time::sleep(Duration::from_secs(2)).await;
        let clients = self.on_leader(&self.app, LIGHT_WRITERS).await;
        let light = Load::start(clients, &self.app, &Op::Set);
        let (end, mut times, mut errors) = (Instant::now() + self.secs, Vec::new(), 0);
        while Instant::now() < end {
            let t = Instant::now();
            match me.auth().me().await {
                Ok(_) => times.push(t.elapsed()),
                Err(_) => errors += 1,
            }
            tokio::time::sleep(ME_EVERY).await;
        }
        times.sort();
        let light = light.stop().await;
        let mut others = Vec::new();
        for load in heavy {
            others.push(load.stop().await);
        }
        let mut row = json!({
            "kind": kind,
            "light": light,
            "me": {
                "p50Ms": pct(&times, 0.5),
                "p99Ms": pct(&times, 0.99),
                "errors": errors,
            },
            "others": others,
        });
        self.note(&mut row, before, leader);
        row
    }

    async fn run(self) -> Value {
        let work = |rounds, every, one_in| Op::Work {
            rounds,
            every,
            one_in,
        };
        // The rounds that use 10M fuel: the most that still cost one call unit.
        let (mut one, mut two) = (0_u32, 1 << 16);
        while self.cost(&work(two, 0, 1), 1).await.1 < 1.5 {
            (one, two) = (two, two * 2);
        }
        while two - one > two / 200 {
            let mid = one + (two - one) / 2;
            if self.cost(&work(mid, 0, 1), 1).await.1 < 1.5 {
                one = mid;
            } else {
                two = mid;
            }
        }
        let nothing = self.cost(&work(0, 0, 1), 100).await.0;
        let ten_million = self.cost(&work(one, 0, 1), 100).await.0 - nothing;
        let rounds = u32::try_from(u64::from(one) * HEAVY_FUEL / 10_000_000).unwrap();
        let hold = HOLD.as_secs_f64() * 1e3;
        let linger = match self.linger {
            Some(times) => times,
            None => {
                let took = self.cost(&Op::Linger(10_000), 100).await.0 - nothing;
                (10_000.0 * hold / took) as u32
            }
        };
        let held = self.cost(&Op::Linger(linger), 100).await;

        let guest = work(rounds, 0, 1);
        let mut alone = Vec::new();
        for writers in [1, 16, 64] {
            alone.push(self.alone("always heavy", &guest, writers).await);
        }
        let changing = work(rounds, 0, HEAVY_ONE_IN);
        for writers in [16, 64] {
            alone.push(
                self.alone("1 in 10 heavy, guest work", &changing, writers)
                    .await,
            );
        }
        let calling = work(rounds, rounds / HOST_CALLS, HEAVY_ONE_IN);
        alone.push(self.alone("1 in 10 heavy, host calls", &calling, 16).await);
        let beside = [
            self.beside("nothing", &guest, 0).await,
            self.beside("1 heavy app", &guest, 1).await,
            self.beside("2 heavy apps", &guest, 2).await,
            self.beside("4 holding apps", &Op::Linger(linger), OTHER_APPS)
                .await,
        ];
        json!({
            "roundsFor10MFuel": one,
            "cpuMsFor10MFuel": ten_million,
            "lingerTimes": linger,
            "lingerCpuMs": held.0,
            "lingerUnits": held.1,
            "alone": alone,
            "beside": beside,
        })
    }
}

async fn finish(local: Option<Cluster>, out: Option<String>, report: &Value) -> ! {
    println!("{report:#}");
    if let Some(out) = out {
        std::fs::write(&out, serde_json::to_vec_pretty(report).unwrap()).unwrap();
    }
    // An exit frees RocksDB's caches: a node still writing a snapshot would crash on them.
    if let Some(mut cluster) = local {
        for (i, node) in cluster.nodes.iter_mut().enumerate() {
            let running = node.take().unwrap();
            let store = running.node.engine.store_watch();
            running.stop().await;
            if store.is_open() {
                eprintln!("node {}'s store is still open at the exit", i + 1);
            }
        }
    }
    std::process::exit(0);
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let nodes: u64 = arg("--nodes").map_or(3, |s| s.parse().unwrap());
    let n: usize = arg("--n").map_or(300, |s| s.parse().unwrap());
    let lease = Duration::from_millis(arg("--sys-read-lease-ms").map_or(0, |s| s.parse().unwrap()));
    let urls: Vec<String> = arg("--urls")
        .map(|u| u.split(',').map(str::to_owned).collect())
        .unwrap_or_default();
    let metrics = args.iter().any(|a| a == "--metrics-load");
    let heavy = args.iter().any(|a| a == "--heavy-load");
    let local = if urls.is_empty() {
        Some(
            Cluster::start_with(nodes, |cfg| {
                // merod's Raft timing, not the tests' faster one.
                cfg.raft = calimero_log::Config::default();
                cfg.refresh_rotate_after = calimero_node::api::REFRESH_ROTATE_AFTER;
                cfg.sys_read_lease = lease;
                if metrics || heavy {
                    cfg.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
                }
            })
            .await,
        )
    } else {
        None
    };
    let urls = local.as_ref().map_or(urls, |c| c.urls.clone());
    let policy = Policy {
        allow_mock: local.is_some() || args.iter().any(|a| a == "--allow-mock"),
        ..Policy::default()
    };
    let client_at = |i: usize| Client::connect(&urls[i % urls.len()], policy.clone()).unwrap();

    // An owner with a kv app, signed in on node 1.
    let owner = client_at(0);
    let mut pk = SoftAuthenticator::new("localhost", ORIGIN);
    let _s = owner.sign_up(&mut pk, "latency").await.unwrap();
    let bundle = owner
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = owner
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let _ = owner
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
    // The app's leader and a follower, when this process can tell (else node 1
    // and node 2).
    let leader = local
        .as_ref()
        .and_then(|c| {
            (0..50).find_map(|_| {
                std::thread::sleep(Duration::from_millis(20));
                c.app_leader(&app)
            })
        })
        .unwrap_or(0);
    let follower = (leader + 1) % urls.len();
    let session = owner.session().await.unwrap();
    let at = |i: usize| {
        let c = client_at(i);
        let s = session.clone();
        async move {
            c.use_session(s).await;
            c
        }
    };
    let on_leader = at(leader).await;
    let on_follower = at(follower).await;
    let following = at(follower).await;
    following.follow_leaders(true);

    println!(
        "{} node(s), system read lease {} ms, app leader node {}, follower node {}",
        urls.len(),
        lease.as_millis(),
        leader + 1,
        follower + 1
    );
    let reads = args.iter().any(|a| a == "--read-load");
    if reads || metrics || heavy {
        let secs = Duration::from_secs(arg("--secs").map_or(15, |s| s.parse().unwrap()));
        let c = local.as_ref().expect("a cluster in this process");
        let clients = tokio::runtime::Builder::new_multi_thread()
            .thread_name(CLIENT_THREADS)
            // An ended thread's CPU would count as the nodes'.
            .thread_keep_alive(Duration::from_secs(3600))
            .enable_all()
            .build()
            .unwrap();
        let mut report = json!({ "sysReadLeaseMs": lease.as_millis() as u64 });
        let url = urls[leader].clone();
        if reads {
            let load = read_load(url, session, app.clone(), secs);
            report["reads"] = json!(clients.spawn(load).await.unwrap());
        } else if heavy {
            let mut others = Vec::new();
            for i in 0..OTHER_APPS {
                let body = json!({ "name": format!("kv{i}"), "bundle": bundle });
                others.push(owner.apps().create(typed(body)).await.unwrap().app_id);
            }
            let mut nodes = Vec::new();
            for (running, url) in c.nodes.iter().zip(&urls) {
                let r = running.as_ref().unwrap();
                if let Some(fuel) = arg("--attempt-fuel") {
                    cap_attempts(&r.node, fuel.parse().unwrap());
                }
                let metrics = format!("http://{}/metrics", r.metrics_addr.unwrap());
                nodes.push((Arc::clone(&r.node), url.clone(), metrics));
            }
            let load = Heavy {
                nodes,
                session,
                app: app.clone(),
                others,
                linger: arg("--linger-times").map(|n| n.parse().unwrap()),
                secs,
            };
            report["heavy"] = clients.spawn(load.run()).await.unwrap();
        } else {
            let apps: usize = arg("--apps").map_or(1, |s| s.parse().unwrap());
            more_apps(c, apps).await;
            tokio::time::sleep(Duration::from_secs(10)).await; // idle groups go quiet
            let running = c.nodes[leader].as_ref().unwrap();
            let at = format!("http://{}/metrics", running.metrics_addr.unwrap());
            let node = Arc::clone(&running.node);
            let load = metrics_load(node, at, url, session, app.clone(), (n, secs));
            report["metrics"] = clients.spawn(load).await.unwrap();
            report["apps"] = json!(apps);
        }
        // The heavy load follows its leader, and reports a move.
        assert!(
            heavy || c.app_leader(&app) == Some(leader),
            "the leader moved"
        );
        finish(local, arg("--out"), &report).await;
    }
    if args.iter().any(|a| a == "--follower-load") {
        let secs = Duration::from_secs(arg("--secs").map_or(15, |s| s.parse().unwrap()));
        let beside: usize = arg("--beside").map_or(1500, |s| s.parse().unwrap());
        let followers: Vec<usize> = (0..urls.len()).filter(|i| *i != leader).collect();
        assert_eq!(followers.len(), 2, "one leader and two followers");
        let one_call = |i: usize| {
            let (c, app) = (&on_follower, &app);
            async move { set(c, app, format!("k{i}")).await }
        };
        let leads = |when: &str| {
            let now = local.as_ref().and_then(|c| c.app_leader(&app));
            assert_eq!(now, Some(leader), "the leader moved: {when}");
        };

        let alone = timed("call (follower), nothing else", n, one_call).await;
        leads("alone");

        let mut on_leader = Vec::new();
        for _ in 0..16 {
            on_leader.push(at(leader).await);
        }
        let load = Load::start(on_leader, &app, &Op::Set);
        tokio::time::sleep(Duration::from_secs(2)).await;
        let quiet = timed(
            "call (follower), 16 writers on the leader",
            beside,
            one_call,
        )
        .await;
        let busy = load.stop().await;
        leads("beside the writers");

        let mut spread = Vec::new();
        for writers in [16, 64] {
            let mut clients = Vec::new();
            for w in 0..writers {
                clients.push(at(followers[w % 2]).await);
            }
            let load = Load::start(clients, &app, &Op::Set);
            tokio::time::sleep(secs).await;
            spread.push(load.stop().await);
            leads("writers on the followers");
        }
        let report = json!({
            "sysReadLeaseMs": lease.as_millis() as u64,
            "alone": alone,
            "aloneCalls": n,
            "beside": quiet,
            "besideCalls": beside,
            "besideWriters": busy,
            "followerWrites": spread,
        });
        finish(local, arg("--out"), &report).await;
    }
    println!("| request | p50 ms | p90 ms | p99 ms | errors |");
    println!("|---|---|---|---|---|");
    let mut rows = Vec::new();
    for (where_, c) in [
        ("leader", &on_leader),
        ("follower", &on_follower),
        ("follower, following leaders", &following),
    ] {
        if urls.len() == 1 && where_ != "leader" {
            continue;
        }
        rows.push(
            timed(&format!("me ({where_})"), n, |_| async {
                c.auth().me().await.is_ok()
            })
            .await,
        );
        for (name, consistency) in [
            ("view stale", ViewsRequestConsistency::Stale),
            ("view strong", ViewsRequestConsistency::Strong),
        ] {
            rows.push(
                timed(&format!("{name} ({where_})"), n, |_| {
                    let consistency = consistency.clone();
                    let app = app.clone();
                    async move {
                        c.apps()
                            .view(
                                &app,
                                "get",
                                Some(json!({ "key": "k" })),
                                Some(consistency),
                                None,
                            )
                            .await
                            .is_ok()
                    }
                })
                .await,
            );
        }
        rows.push(
            timed(&format!("call ({where_})"), n, |i| {
                let app = app.clone();
                async move {
                    c.apps()
                        .call(
                            &app,
                            "set",
                            Some(json!({ "key": format!("k{i}"), "value": "v" })),
                            None,
                            None,
                            None,
                        )
                        .await
                        .is_ok()
                }
            })
            .await,
        );
    }
    // Writes under concurrency: `--clients` workers, each writing back to back
    // for `--secs`, on the app's leader.
    let clients: Vec<usize> = arg("--clients")
        .unwrap_or_else(|| "1,4,16".to_owned())
        .split(',')
        .map(|c| c.parse().unwrap())
        .collect();
    let secs = Duration::from_secs(arg("--secs").map_or(5, |s| s.parse().unwrap()));
    println!();
    println!("| writers | calls/s | p50 ms | p99 ms | errors |");
    println!("|---|---|---|---|---|");
    let mut throughput = Vec::new();
    for &n_clients in &clients {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut workers = Vec::new();
        for w in 0..n_clients {
            let c = at(leader).await;
            let app = app.clone();
            let stop = std::sync::Arc::clone(&stop);
            workers.push(tokio::spawn(async move {
                let (mut times, mut errors, mut i) = (Vec::new(), 0_usize, 0_u64);
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    i += 1;
                    let t = Instant::now();
                    let ok = c
                        .apps()
                        .call(
                            &app,
                            "set",
                            Some(json!({ "key": format!("w{w}-{}", i % 64), "value": "v" })),
                            None,
                            None,
                            None,
                        )
                        .await
                        .is_ok();
                    if ok {
                        times.push(t.elapsed());
                    } else {
                        errors += 1;
                    }
                }
                (times, errors)
            }));
        }
        let started = Instant::now();
        tokio::time::sleep(secs).await;
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let measured = started.elapsed().as_secs_f64();
        let (mut all, mut errors) = (Vec::new(), 0);
        for w in workers {
            let (t, e) = w.await.unwrap();
            all.extend(t);
            errors += e;
        }
        all.sort();
        let rate = all.len() as f64 / measured;
        println!(
            "| {n_clients} | {rate:.0} | {:.2} | {:.2} | {errors} |",
            pct(&all, 0.5),
            pct(&all, 0.99)
        );
        throughput.push(json!({
            "writers": n_clients,
            "callsPerSecond": rate,
            "p50Ms": pct(&all, 0.5),
            "p99Ms": pct(&all, 0.99),
            "errors": errors,
        }));
    }
    let report = json!({
        "nodes": urls.len(),
        "sysReadLeaseMs": lease.as_millis() as u64,
        "rows": rows,
        "writes": throughput,
    });
    finish(local, arg("--out"), &report).await;
}
