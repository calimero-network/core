//! Call throughput through a 3-node cluster in one process: the real node,
//! sealed channels, mock attestation, the kv fixture's `set`, each call
//! sent to the app's leader. Calls per second and p50 / p99 latency for:
//!
//! - one app, 1 call in flight;
//! - one app, 16 and 64 in flight;
//! - two apps, 64 in flight each, both led by the same node;
//! - two apps, 64 in flight each, led by different nodes;
//! - session refreshes, 64 sessions refreshing back to back on all three
//!   nodes, with every refresh exchanging its token in the system log (the
//!   harness's `refresh_rotate_after` of zero, what every refresh did before
//!   `api::REFRESH_ROTATE_AFTER`), then on a cluster that keeps young tokens
//!   (the production default). Each row reports the entries the system log
//!   appended per second: the system group is one Raft group per cluster, so
//!   that rate, not the refreshes, is what bounds the cluster's active users;
//! - authenticated reads, 64 sessions reading their own account back to back
//!   (`GET /auth/me`): no write, only the access check every request with a
//!   session makes (root's read-index round and its session group's).
//!
//! Each row of calls also reports, per call, the syncs of the write-ahead log the
//! three nodes made, the appends their followers answered (appends that wait together
//! share a sync, so there can be more of them than syncs) and the CPU time of the whole process.
//!
//! Two apps at about twice one app's rate means the limit is per app (each
//! app's group proposes one call at a time, `calimero_log::Group::propose`);
//! two apps sharing one app's rate means it is per node. Beside it, one synced
//! RocksDB write on the same disk, so the rate can be held against
//! 1 ÷ (syncs per call × sync time).
//!
//! ```text
//! cargo bench -p calimero-node --bench cluster_throughput -- [--secs 10] [--peer-rtt-ms 2] [--sys-read-lease-ms 0] [--out FILE.json]
//! ```
//!
//! `--peer-rtt-ms` puts a delay proxy in front of each node for the traffic
//! its peers send it (Raft RPCs and forwards), half the round trip each way,
//! so the rows approximate nodes on separate machines. Clients still reach
//! the nodes directly. The nodes share this machine's cores and disk either way.
//!
//! `--sys-read-lease-ms` sets `Config::sys_read_lease`: zero (the default) runs
//! a system read-index round for every access check, a non-zero window reuses a
//! recent confirmed index, which the auth-heavy session-refresh rows show as
//! higher throughput and fewer system log entries per second.
//!
//! Builds the kv component `apps/fixture-kv` (see `tests/harness/cluster.rs`).
//! Not a criterion bench: one run is a few seconds of load per row, reported once.

#![allow(
    clippy::disallowed_methods,
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use calimero_client::Client;
use serde_json::{json, Value};

#[path = "../tests/harness/cluster.rs"]
#[allow(
    dead_code,
    reason = "shared with tests/it/cluster.rs, which uses the parts this bench does not"
)]
mod harness;

use harness::{kv_wasm, signed_up, typed, Cluster};

/// Calls each worker keeps in flight: one at a time, back to back.
const WIDE: usize = 64;

/// Unmeasured load before each row, so leases, sessions and caches are warm.
const WARM_UP: Duration = Duration::from_secs(2);

/// Synced writes timed for the sync figure.
const SYNC_SAMPLES: usize = 200;

struct Row {
    name: &'static str,
    in_flight: usize,
    /// The node leading each app when the row ended (1-based; 0: none).
    leaders: Vec<u64>,
    /// Each app's own calls per second.
    per_app: Vec<f64>,
    calls: usize,
    errors: usize,
    secs: f64,
    p50_ms: f64,
    p99_ms: f64,
    /// What the calls cost the three nodes together, when the row measures it.
    cost: Option<Cost>,
    /// Entries the system log appended per second over the row, when the row
    /// measures it.
    system_entries: Option<f64>,
    /// Entries the session groups appended per second over the row (sessions
    /// sharded), when the row measures it.
    session_entries: Option<f64>,
}

/// Counts since the process started, or between two such reads ([`Cost::since`]).
#[derive(Clone, Copy)]
struct Cost {
    wal_syncs: u64,
    follower_appends: u64,
    cpu: Duration,
}

impl Cost {
    fn now() -> Self {
        // SAFETY: getrusage writes only the struct it is handed.
        let mut u: libc::rusage = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        let _ = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) };
        let t = |v: libc::timeval| {
            Duration::from_secs(v.tv_sec as u64) + Duration::from_micros(v.tv_usec as u64)
        };
        Self {
            wal_syncs: calimero_log::timings::WAL_SYNC.snapshot().count,
            follower_appends: calimero_log::timings::APPEND.snapshot().count,
            cpu: t(u.ru_utime) + t(u.ru_stime),
        }
    }

    fn since(self, start: Self) -> Self {
        Self {
            wal_syncs: self.wal_syncs - start.wal_syncs,
            follower_appends: self.follower_appends - start.follower_appends,
            cpu: self.cpu - start.cpu,
        }
    }
}

impl Row {
    /// `(syncs, follower appends, CPU ms)` per answered call.
    fn cost_per_call(&self) -> Option<(f64, f64, f64)> {
        let (cost, calls) = (self.cost?, self.calls as f64);
        Some((
            cost.wal_syncs as f64 / calls,
            cost.follower_appends as f64 / calls,
            cost.cpu.as_secs_f64() * 1e3 / calls,
        ))
    }

    fn per_sec(&self) -> f64 {
        self.calls as f64 / self.secs
    }

    fn json(&self) -> Value {
        let cost = self.cost_per_call();
        json!({
            "name": self.name,
            "apps": self.per_app.len(),
            "inFlightPerApp": self.in_flight,
            "leaderNodes": self.leaders,
            "callsPerSecondPerApp": self.per_app,
            "calls": self.calls,
            "errors": self.errors,
            "seconds": self.secs,
            "callsPerSecond": self.per_sec(),
            "p50Ms": self.p50_ms,
            "p99Ms": self.p99_ms,
            "walSyncsPerCall": cost.map(|c| c.0),
            "followerAppendsPerCall": cost.map(|c| c.1),
            "cpuMsPerCall": cost.map(|c| c.2),
            "systemEntriesPerSecond": self.system_entries,
            "sessionGroupEntriesPerSecond": self.session_entries,
        })
    }
}

fn pct(sorted: &[Duration], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[i.min(sorted.len() - 1)].as_secs_f64() * 1e3
}

/// One app under load, and the client (signed in on its leader's node) that
/// calls it.
struct Target {
    client: Arc<Client>,
    app: String,
}

/// `in_flight` workers per target, each calling `set` back to back, measured
/// for `secs` after the warm-up.
async fn load(
    c: &Cluster,
    name: &'static str,
    targets: &[Target],
    in_flight: usize,
    secs: Duration,
) -> Row {
    let measuring = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let mut workers = Vec::new();
    for (t, target) in targets.iter().enumerate() {
        for w in 0..in_flight {
            let client = Arc::clone(&target.client);
            let app = target.app.clone();
            let measuring = Arc::clone(&measuring);
            let stop = Arc::clone(&stop);
            workers.push(tokio::spawn(async move {
                let mut times = Vec::new();
                let mut errors = 0;
                let mut n = 0_u64;
                while !stop.load(Ordering::Relaxed) {
                    n += 1;
                    let args = json!({ "key": format!("t{t}-w{w}-{n}"), "value": "x" });
                    let start = Instant::now();
                    let ok = client
                        .apps()
                        .call(&app, "set", Some(args), None, None, None)
                        .await
                        .is_ok();
                    let took = start.elapsed();
                    if !measuring.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
                        continue;
                    }
                    if ok {
                        times.push(took);
                    } else {
                        errors += 1;
                    }
                }
                (t, times, errors)
            }));
        }
    }
    tokio::time::sleep(WARM_UP).await;
    let cost = Cost::now();
    measuring.store(true, Ordering::Relaxed);
    let start = Instant::now();
    tokio::time::sleep(secs).await;
    stop.store(true, Ordering::Relaxed);
    let measured = start.elapsed().as_secs_f64();
    let cost = Cost::now().since(cost);
    let mut all = Vec::new();
    let mut per_app = vec![0_usize; targets.len()];
    let mut errors = 0;
    for w in workers {
        let (t, times, e) = w.await.expect("a worker ran");
        per_app[t] += times.len();
        all.extend(times);
        errors += e;
    }
    all.sort();
    Row {
        name,
        in_flight,
        leaders: targets
            .iter()
            .map(|t| c.app_leader(&t.app).map_or(0, |i| i as u64 + 1))
            .collect(),
        per_app: per_app.iter().map(|n| *n as f64 / measured).collect(),
        calls: all.len(),
        errors,
        secs: measured,
        p50_ms: pct(&all, 0.5),
        p99_ms: pct(&all, 0.99),
        cost: Some(cost),
        system_entries: None,
        session_entries: None,
    }
}

/// The system log's last index, as the node that leads it holds it, and that
/// node (an index into the cluster).
fn system_log(c: &Cluster) -> (u64, usize) {
    c.nodes
        .iter()
        .enumerate()
        .find_map(|(i, r)| {
            let s = r.as_ref()?.node.system.status();
            s.is_leader.then(|| (s.last_log.unwrap_or(0), i))
        })
        .unwrap_or((0, 0))
}

/// What each session of [`sessions_back_to_back`] does in a loop.
#[derive(Clone, Copy)]
enum SessionLoad {
    /// Exchange its refresh token (`POST /auth/refresh`).
    Refresh,
    /// Read its own account (`GET /auth/me`): a credentialed request that
    /// writes nothing, the access check every call of an app makes first.
    Me,
}

/// `sessions` sessions of one account, signed in round the three nodes, each
/// refreshing back to back on its node for `secs` after the warm-up: the
/// refreshes per second, and the entries the system log took meanwhile.
async fn refreshes(c: &Cluster, name: &'static str, sessions: usize, secs: Duration) -> Row {
    sessions_back_to_back(c, name, sessions, secs, SessionLoad::Refresh).await
}

/// [`refreshes`] with any [`SessionLoad`]: each session doing it back to back.
async fn sessions_back_to_back(
    c: &Cluster,
    name: &'static str,
    sessions: usize,
    secs: Duration,
    load: SessionLoad,
) -> Row {
    let who = match load {
        SessionLoad::Refresh => "refresher",
        SessionLoad::Me => "reader",
    };
    let (_owner, mut pk) = signed_up(c, 0, who).await;
    let mut clients = Vec::new();
    for s in 0..sessions {
        clients.push(signed_in(c, &mut pk, s % 3).await);
    }
    let measuring = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let mut workers = Vec::new();
    for client in clients {
        let measuring = Arc::clone(&measuring);
        let stop = Arc::clone(&stop);
        workers.push(tokio::spawn(async move {
            let mut times = Vec::new();
            let mut errors = 0;
            while !stop.load(Ordering::Relaxed) {
                let start = Instant::now();
                let ok = match load {
                    SessionLoad::Refresh => client.refresh().await.is_ok(),
                    SessionLoad::Me => client.auth().me().await.is_ok(),
                };
                let took = start.elapsed();
                if !measuring.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed) {
                    continue;
                }
                if ok {
                    times.push(took);
                } else {
                    errors += 1;
                }
            }
            (times, errors)
        }));
    }
    tokio::time::sleep(WARM_UP).await;
    let (first, leader) = system_log(c);
    let sessions_first = session_log(c);
    measuring.store(true, Ordering::Relaxed);
    let start = Instant::now();
    tokio::time::sleep(secs).await;
    stop.store(true, Ordering::Relaxed);
    let measured = start.elapsed().as_secs_f64();
    let (last, _) = system_log(c);
    let sessions_last = session_log(c);
    let mut all = Vec::new();
    let mut errors = 0;
    for w in workers {
        let (times, e) = w.await.expect("a worker ran");
        all.extend(times);
        errors += e;
    }
    all.sort();
    Row {
        name,
        in_flight: sessions,
        leaders: vec![leader as u64 + 1],
        per_app: vec![all.len() as f64 / measured],
        calls: all.len(),
        errors,
        secs: measured,
        p50_ms: pct(&all, 0.5),
        p99_ms: pct(&all, 0.99),
        cost: None,
        system_entries: Some(last.saturating_sub(first) as f64 / measured),
        session_entries: Some(sessions_last.saturating_sub(sessions_first) as f64 / measured),
    }
}

/// The entries the session groups hold, summed, as the first running node sees
/// them (every system voter hosts every session group).
fn session_log(c: &Cluster) -> u64 {
    c.nodes
        .iter()
        .flatten()
        .next()
        .map_or(0, |r| r.node.session_log_entries())
}

/// Make node `to` (an index into the cluster) lead `app`: it calls an
/// election, which it wins once its log is as long as the leader's
/// (`Group::transfer_leader` is the leader's to call).
async fn lead_on(c: &Cluster, app: &str, to: usize) {
    let target = c.nodes[to]
        .as_ref()
        .and_then(|r| r.node.hosted(app))
        .expect("every node hosts the app");
    for _ in 0..50 {
        if c.app_leader(app) == Some(to) {
            return;
        }
        let _ = target.raft().trigger().elect(false).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("{app} never moved to node {}", to + 1);
}

/// The time of one synced RocksDB write of a small batch, on the disk the
/// cluster's temp dirs are on: (median, mean) in ms, and the unsynced median.
fn sync_time() -> (f64, f64, f64) {
    let dir = tempfile::tempdir().expect("a temp dir");
    let mut options = rocksdb::Options::default();
    options.create_if_missing(true);
    let db = rocksdb::DB::open(&options, dir.path()).expect("rocksdb opens");
    let time_writes = |synced: bool| {
        let mut opts = rocksdb::WriteOptions::default();
        opts.set_sync(synced);
        let mut times = Vec::with_capacity(SYNC_SAMPLES);
        for i in 0..SYNC_SAMPLES {
            let mut batch = rocksdb::WriteBatch::default();
            let key = [u64::from(synced), i as u64];
            batch.put(format!("{key:?}"), [0xAB_u8; 256]);
            let start = Instant::now();
            db.write_opt(batch, &opts).expect("the write lands");
            times.push(start.elapsed());
        }
        let mean = times.iter().map(Duration::as_secs_f64).sum::<f64>() / times.len() as f64;
        times.sort();
        (pct(&times, 0.5), mean * 1e3)
    };
    let (synced, mean) = time_writes(true);
    let (unsynced, _) = time_writes(false);
    (synced, mean, unsynced)
}

/// A TCP proxy on a free local port that forwards to `upstream` (`host:port`),
/// each byte arriving `one_way` later than it was sent, in both directions.
/// Threads, not tasks: tokio's timer rounds sleeps up to whole milliseconds.
fn delay_proxy(upstream: String, one_way: Duration) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("the proxy binds");
    let port = listener.local_addr().expect("a local address").port();
    let _accept = std::thread::spawn(move || {
        for down in listener.incoming() {
            let Ok(down) = down else { continue };
            let Ok(up) = TcpStream::connect(&upstream) else {
                continue;
            };
            let _ = down.set_nodelay(true);
            let _ = up.set_nodelay(true);
            pipe(
                down.try_clone().expect("clones"),
                up.try_clone().expect("clones"),
                one_way,
            );
            pipe(up, down, one_way);
        }
    });
    port
}

/// Copy `from` to `to`, holding each chunk until `delay` after it was read.
fn pipe(mut from: TcpStream, mut to: TcpStream, delay: Duration) {
    let (tx, rx) = mpsc::channel::<(Instant, Vec<u8>)>();
    let _read = std::thread::spawn(move || {
        let mut buf = vec![0_u8; 64 * 1024];
        loop {
            match from.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx
                        .send((Instant::now() + delay, buf[..n].to_vec()))
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    });
    let _write = std::thread::spawn(move || {
        for (due, bytes) in rx {
            let now = Instant::now();
            if due > now {
                std::thread::sleep(due - now);
            }
            if to.write_all(&bytes).is_err() {
                break;
            }
        }
        let _ = to.shutdown(Shutdown::Write);
    });
}

/// Point every node's peer URLs, except its own, at a delay proxy in front of
/// that peer: `rtt` / 2 each way. One proxy per node, made the first time a
/// node names it.
fn delayed_peers(rtt: Duration) -> impl Fn(&mut calimero_node::Config) {
    let proxies: Mutex<HashMap<String, String>> = Mutex::default();
    move |cfg| {
        let own = cfg.public_url.clone();
        for url in cfg.peers.values_mut() {
            if *url == own {
                continue;
            }
            let mut proxies = proxies.lock().expect("not poisoned");
            let proxied = proxies.entry(url.clone()).or_insert_with(|| {
                let upstream = url
                    .trim_start_matches("http://")
                    .trim_end_matches('/')
                    .to_owned();
                format!("http://127.0.0.1:{}/", delay_proxy(upstream, rtt / 2))
            });
            url.clone_from(proxied);
        }
    }
}

async fn signed_in(
    c: &Cluster,
    pk: &mut calimero_identity::testing::SoftAuthenticator,
    node: usize,
) -> Arc<Client> {
    let client = c.client(node);
    let _s = client.sign_in(pk).await.expect("signs in");
    Arc::new(client)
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
    let secs = Duration::from_secs_f64(
        arg("--secs")
            .map_or(Ok(10.0), |s| s.parse())
            .expect("--secs is a number"),
    );
    let out = arg("--out");
    let peer_rtt = Duration::from_secs_f64(
        arg("--peer-rtt-ms")
            .map_or(Ok(0.0), |s| s.parse::<f64>())
            .expect("--peer-rtt-ms is a number")
            / 1e3,
    );
    // The read-index lease (`Config::sys_read_lease`): zero runs a system
    // read-index round for every access check (the default), a non-zero value
    // reuses a recent confirmed index within the window, so the auth-heavy
    // rows (session refreshes) spend fewer rounds on the system group.
    let sys_lease = Duration::from_millis(
        arg("--sys-read-lease-ms")
            .map_or(Ok(0), |s| s.parse::<u64>())
            .expect("--sys-read-lease-ms is a number"),
    );

    let (sync_ms, sync_mean_ms, unsynced_ms) = sync_time();
    println!("one synced RocksDB write: median {sync_ms:.3} ms (mean {sync_mean_ms:.3} ms); unsynced {unsynced_ms:.3} ms");

    // merod's Raft timing, not the tests' faster one: under 128 calls in
    // flight the tests' 500 ms election timeout can fire on a busy machine.
    let delay = (!peer_rtt.is_zero()).then(|| delayed_peers(peer_rtt));
    let mut c = Cluster::start_with(3, |cfg| {
        cfg.raft = calimero_log::Config::default();
        cfg.sys_read_lease = sys_lease;
        if let Some(delay) = &delay {
            delay(cfg);
        }
    })
    .await;
    println!("peer round trip: {} ms", peer_rtt.as_secs_f64() * 1e3);
    println!("system read-index lease: {} ms", sys_lease.as_millis());
    let (owner, mut pk) = signed_up(&c, 0, "bench").await;
    let bundle = owner
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .expect("uploads");
    let a = owner
        .apps()
        .create(typed(json!({ "name": "a", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .expect("app a");
    let b = owner
        .apps()
        .create(typed(json!({ "name": "b", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .expect("app b");
    let _ = owner
        .apps()
        .call(
            &a,
            "set",
            Some(json!({ "key": "warm", "value": "x" })),
            None,
            None,
            None,
        )
        .await
        .expect("a answers");
    let _ = owner
        .apps()
        .call(
            &b,
            "set",
            Some(json!({ "key": "warm", "value": "x" })),
            None,
            None,
            None,
        )
        .await
        .expect("b answers");

    let mut clients = Vec::new();
    for node in 0..3 {
        clients.push(signed_in(&c, &mut pk, node).await);
    }
    let target = |app: &str, node: usize| Target {
        client: Arc::clone(&clients[node]),
        app: app.to_owned(),
    };

    let mut rows = Vec::new();
    // Both apps led by node 1 first, then b moved to node 2.
    lead_on(&c, &a, 0).await;
    lead_on(&c, &b, 0).await;
    for (name, apps, in_flight) in [
        ("1 app, 1 in flight", 1, 1),
        ("1 app, 16 in flight", 1, 16),
        ("1 app, 64 in flight", 1, WIDE),
        ("2 apps, 64 in flight each, same leader node", 2, WIDE),
    ] {
        let targets: Vec<Target> = [&a, &b][..apps].iter().map(|app| target(app, 0)).collect();
        rows.push(load(&c, name, &targets, in_flight, secs).await);
    }
    lead_on(&c, &b, 1).await;
    let targets = [target(&a, 0), target(&b, 1)];
    rows.push(
        load(
            &c,
            "2 apps, 64 in flight each, different leader nodes",
            &targets,
            WIDE,
            secs,
        )
        .await,
    );
    // The harness's clusters exchange every refresh token in the log.
    rows.push(
        refreshes(
            &c,
            "session refreshes, 64 sessions, every refresh exchanged",
            WIDE,
            secs,
        )
        .await,
    );
    for i in 0..3 {
        c.stop(i).await;
    }
    let mut kept = Cluster::start_with(3, |cfg| {
        cfg.raft = calimero_log::Config::default();
        cfg.refresh_rotate_after = calimero_node::api::REFRESH_ROTATE_AFTER;
        cfg.sys_read_lease = sys_lease;
        if let Some(delay) = &delay {
            delay(cfg);
        }
    })
    .await;
    rows.push(
        refreshes(
            &kept,
            "session refreshes, 64 sessions, young tokens kept",
            WIDE,
            secs,
        )
        .await,
    );
    rows.push(
        sessions_back_to_back(
            &kept,
            "authenticated reads (GET /auth/me), 64 sessions",
            WIDE,
            secs,
            SessionLoad::Me,
        )
        .await,
    );
    for i in 0..3 {
        kept.stop(i).await;
    }

    println!();
    println!("| scenario | leader node(s) | calls/s | per app | p50 | p99 | errors | WAL syncs, follower appends, CPU per call | system log entries/s | session group entries/s |");
    println!("|---|---|---|---|---|---|---|---|---|---|");
    for r in &rows {
        let per_app: Vec<String> = r.per_app.iter().map(|x| format!("{x:.1}")).collect();
        let entries = r
            .system_entries
            .map_or_else(|| "-".to_owned(), |e| format!("{e:.1}"));
        let session_entries = r
            .session_entries
            .map_or_else(|| "-".to_owned(), |e| format!("{e:.1}"));
        let cost = r.cost_per_call().map_or_else(
            || "-".to_owned(),
            |(syncs, appends, cpu)| format!("{syncs:.2}, {appends:.2}, {cpu:.2} ms"),
        );
        println!(
            "| {} | {:?} | {:.1} | {} | {:.2} ms | {:.2} ms | {} | {cost} | {} | {session_entries} |",
            r.name,
            r.leaders,
            r.per_sec(),
            per_app.join(" + "),
            r.p50_ms,
            r.p99_ms,
            r.errors,
            entries
        );
    }
    let one = rows[2].per_sec();
    let same = rows[3].per_sec();
    let apart = rows[4].per_sec();
    println!(
        "\n2 apps / 1 app at 64 in flight: {:.2}x on one leader node, {:.2}x on two; 1 ÷ sync time = {:.0}/s",
        same / one,
        apart / one,
        1e3 / sync_ms
    );
    if let Some(out) = out {
        let report = json!({
            "bench": "cluster_throughput",
            "nodes": 3,
            "secondsPerRow": secs.as_secs_f64(),
            "peerRoundTripMs": peer_rtt.as_secs_f64() * 1e3,
            "cores": std::thread::available_parallelism().map_or(0, |n| n.get()),
            "syncedWriteMedianMs": sync_ms,
            "syncedWriteMeanMs": sync_mean_ms,
            "unsyncedWriteMedianMs": unsynced_ms,
            "rows": rows.iter().map(Row::json).collect::<Vec<_>>(),
            "twoAppsOverOneSameLeader": same / one,
            "twoAppsOverOneDifferentLeaders": apart / one,
        });
        std::fs::write(
            &out,
            serde_json::to_vec_pretty(&report).expect("serializes"),
        )
        .expect("writes the report");
        println!("wrote {out}");
    }
}
