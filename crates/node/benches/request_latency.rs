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
//! cargo bench -p calimero-node --bench request_latency -- [--nodes 3] [--n 300] \
//!     [--sys-read-lease-ms 0] [--clients 1,4,16] [--secs 5] [--urls URL,URL,...] [--allow-mock] \
//!     [--out FILE.json]
//! ```

#![allow(
    clippy::unwrap_used,
    reason = "a bench's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::time::{Duration, Instant};

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::{Client, Policy};
use calimero_identity::testing::SoftAuthenticator;
use serde_json::{json, Value};

#[path = "../tests/harness/cluster.rs"]
#[allow(
    dead_code,
    reason = "shared with tests/it/cluster.rs, which uses the parts this bench does not"
)]
mod harness;

use harness::{kv_wasm, typed, Cluster, ORIGIN};

#[allow(
    dead_code,
    reason = "shared with state_compression, which uses the CBOR form"
)]
mod realistic;

const SEED: u64 = 7; // fixed: the same records every run
const BATCH_BYTES: usize = 256 << 10; // records written by one call of the fill
const BATCH_ROWS: usize = 1000;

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
    let args = json!({ "key": key, "value": "v" });
    c.apps()
        .call(app, "set", Some(args), None, None, None)
        .await
        .is_ok()
}

/// Writers calling `set` back to back, one per client, until stopped.
struct Load {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    workers: Vec<tokio::task::JoinHandle<(Vec<Duration>, usize)>>,
    started: Instant,
}

impl Load {
    fn start(clients: Vec<Client>, app: &str) -> Self {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let started = Instant::now();
        let workers = clients
            .into_iter()
            .enumerate()
            .map(|(w, c)| {
                let (app, stop) = (app.to_owned(), std::sync::Arc::clone(&stop));
                tokio::spawn(async move {
                    let (mut times, mut errors, mut i) = (Vec::new(), 0, 0_u64);
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        i += 1;
                        let t = Instant::now();
                        if set(&c, &app, format!("w{w}-{}", i % 64)).await {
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
        }
    }

    async fn stop(self) -> Value {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let measured = self.started.elapsed().as_secs_f64();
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
            "errors": errors,
        })
    }
}

/// Creates `--apps` apps, the keys of `--api-keys` taking turns, each in its own of `--orgs`, and writes `--bytes` of records
/// into each, app `i` of kind `i` (one app: every kind in turn), and `--files` files of `--file-bytes` each,
/// `--at-once` apps at a time (8). One at a time, their first leaders take exact turns over the nodes.
/// Leaves the app ids in `--out`.
async fn fill(urls: &[String], policy: &Policy, arg: &dyn Fn(&str) -> Option<String>) {
    let wasm = std::fs::read(arg("--wasm").unwrap()).unwrap();
    let keys: Vec<String> = arg("--api-keys")
        .unwrap()
        .split(',')
        .map(str::to_owned)
        .collect();
    let apps: usize = arg("--apps").unwrap().parse().unwrap();
    let bytes: usize = arg("--bytes").unwrap().parse().unwrap();
    let files: usize = arg("--files").map_or(0, |s| s.parse().unwrap());
    let file_bytes: usize = arg("--file-bytes").map_or(1, |s| s.parse().unwrap());
    let orgs = arg("--orgs").unwrap();
    let mut owners = Vec::new();
    for (key, org) in keys.iter().zip(orgs.split(',')) {
        let c = Client::connect(&urls[0], policy.clone()).unwrap();
        c.use_api_key(key).await;
        c.follow_leaders(true);
        let bundle = c.packages().bundle_put(wasm.clone()).await.unwrap().hash;
        owners.push((std::sync::Arc::new(c), bundle, org.to_owned()));
    }
    let at_once = arg("--at-once").map_or(8, |s| s.parse().unwrap());
    let places = std::sync::Arc::new(tokio::sync::Semaphore::new(at_once));
    let mut filling = Vec::new();
    for i in 0..apps {
        let (c, bundle, org) = owners[i % owners.len()].clone();
        let key = keys[i % keys.len()].clone();
        let places = std::sync::Arc::clone(&places);
        filling.push(tokio::spawn(async move {
            let _place = places.acquire_owned().await.unwrap();
            let new = json!({ "name": format!("kv{i}"), "bundle": bundle, "org": org });
            let app = c.apps().create(typed(new)).await.unwrap().app_id;
            let mut kinds: Vec<_> = (realistic::APPS.iter())
                .map(|kind| realistic::Records::new(kind, SEED + i as u64))
                .collect();
            let (mut written, mut row, mut batches) = (0, 0_u64, 0);
            let mut writes = tokio::task::JoinSet::new();
            while written < bytes {
                let kind = if apps == 1 { batches } else { i } % kinds.len();
                let (mut rows, mut size) = (serde_json::Map::new(), 0);
                while size < BATCH_BYTES && rows.len() < BATCH_ROWS && written + size < bytes {
                    let value = kinds[kind].json(row);
                    size += value.len();
                    let _none = rows.insert(format!("r{row}"), Value::String(value));
                    row += 1;
                }
                written += size;
                batches += 1;
                let (c, app) = (std::sync::Arc::clone(&c), app.clone());
                let _task = writes.spawn(async move {
                    let args = json!({ "rows": rows });
                    let done = c.apps().call(&app, "setMany", Some(args), None, None, None);
                    let _out = done.await.unwrap();
                });
                if writes.len() >= 4 {
                    writes.join_next().await.unwrap().unwrap();
                }
            }
            while let Some(done) = writes.join_next().await {
                done.unwrap();
            }
            let mut left = files;
            while left > 0 {
                let count = left.min(100).min((16 << 20) / file_bytes);
                let seed = (i as u32) << 16 | (left / count) as u32;
                let args = json!({ "seed": seed, "count": count, "len": file_bytes });
                let done = c
                    .apps()
                    .call(&app, "putFiles", Some(args), None, None, None);
                let _out = done.await.unwrap();
                left -= count;
            }
            json!({ "app": app, "key": key })
        }));
    }
    let mut out = Vec::new();
    for f in filling {
        out.push(f.await.unwrap());
    }
    std::fs::write(arg("--out").unwrap(), serde_json::to_vec(&out).unwrap()).unwrap();
}

/// `--writers` clients writing records of every kind to `--app` for `--secs`, on `--urls`' first.
async fn write_records(url: &str, policy: &Policy, arg: &dyn Fn(&str) -> Option<String>) {
    let (app, key) = (arg("--app").unwrap(), arg("--api-key").unwrap());
    let writers: usize = arg("--writers").unwrap().parse().unwrap();
    let until = Instant::now() + Duration::from_secs(arg("--secs").unwrap().parse().unwrap());
    let mut workers = Vec::new();
    for w in 0..writers {
        let c = Client::connect(url, policy.clone()).unwrap();
        c.use_api_key(&key).await;
        let app = app.clone();
        workers.push(tokio::spawn(async move {
            let kind = realistic::APPS[w % realistic::APPS.len()];
            let mut records = realistic::Records::new(kind, SEED + w as u64);
            let (mut times, mut errors, mut i) = (Vec::new(), 0, 0_u64);
            while Instant::now() < until {
                i += 1;
                let args = json!({ "key": format!("w{w}-{}", i % 512), "value": records.json(i) });
                let t = Instant::now();
                match c
                    .apps()
                    .call(&app, "set", Some(args), None, None, None)
                    .await
                {
                    Ok(_) => times.push(t.elapsed()),
                    Err(e) => {
                        errors += 1;
                        eprintln!("write refused: {:?}", e.code());
                    }
                }
            }
            (times, errors)
        }));
    }
    let started = Instant::now();
    let (mut all, mut errors) = (Vec::new(), 0);
    for w in workers {
        let (t, e) = w.await.unwrap();
        all.extend(t);
        errors += e;
    }
    let secs = started.elapsed().as_secs_f64();
    all.sort();
    let report = json!({
        "calls": all.len(),
        "callsPerSecond": all.len() as f64 / secs,
        "p50Ms": pct(&all, 0.5),
        "p99Ms": pct(&all, 0.99),
        "errors": errors,
    });
    std::fs::write(arg("--out").unwrap(), serde_json::to_vec(&report).unwrap()).unwrap();
}

/// Overwrites records of the apps of `--load` (`[{ app, key, url }]`, app `i` as [`fill`] filled it)
/// for `--secs`: `--rate` calls a second at fixed times, or with `--writers` that many back to back.
/// Answers each call's start (Unix ms), its time in microseconds, from when it was due, and whether
/// it was taken.
async fn overwrite(policy: &Policy, arg: &dyn Fn(&str) -> Option<String>) {
    let load: Vec<Value> =
        serde_json::from_slice(&std::fs::read(arg("--load").unwrap()).unwrap()).unwrap();
    let secs: f64 = arg("--secs").unwrap().parse().unwrap();
    let text = |v: &Value, of: &str| v[of].as_str().unwrap().to_owned();
    let mut apps = Vec::new();
    for (i, to) in load.iter().enumerate() {
        let c = Client::connect(&text(to, "url"), policy.clone()).unwrap();
        c.use_api_key(&text(to, "key")).await;
        let kind = realistic::APPS[i % realistic::APPS.len()];
        let mut records = realistic::Records::new(kind, SEED + 1000 + i as u64);
        let rows: Vec<String> = (0..512).map(|row| records.json(row)).collect();
        apps.push(std::sync::Arc::new((c, text(to, "app"), rows)));
    }
    let apps = std::sync::Arc::new(apps);
    let one = |n: usize, due: Instant| {
        let app = std::sync::Arc::clone(&apps[n % apps.len()]);
        async move {
            let (c, id, rows) = &*app;
            let row = n / 7 % rows.len();
            let args = json!({ "key": format!("r{row}"), "value": rows[row] });
            let done = c.apps().call(id, "set", Some(args), None, None, None).await;
            if let Err(e) = &done {
                eprintln!("write refused: {:?}", e.code());
            }
            let took = due.elapsed();
            let ended = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            let start = ended.unwrap().saturating_sub(took).as_millis() as u64;
            (start, took.as_micros() as u64, done.is_ok())
        }
    };
    // One each unmeasured: the channel, and the app's code.
    for n in 0..apps.len() {
        assert!(one(n, Instant::now()).await.2, "app {n} takes no write");
    }
    let began = Instant::now();
    let mut calls = Vec::new();
    if let Some(rate) = arg("--rate") {
        let rate: f64 = rate.parse().unwrap();
        let mut sent = tokio::task::JoinSet::new();
        for n in 0..(rate * secs) as usize {
            let due = began + Duration::from_secs_f64(n as f64 / rate);
            tokio::time::sleep_until(due.into()).await;
            let _task = sent.spawn(one(n, due));
        }
        calls = sent.join_all().await;
    } else {
        let writers: usize = arg("--writers").unwrap().parse().unwrap();
        let workers = (0..writers).map(|w| async move {
            let (mut done, mut n) = (Vec::new(), w);
            while began.elapsed().as_secs_f64() < secs {
                done.push(one(n, Instant::now()).await);
                n += writers;
            }
            done
        });
        for done in futures_util::future::join_all(workers).await {
            calls.extend(done);
        }
    }
    std::fs::write(arg("--out").unwrap(), serde_json::to_vec(&calls).unwrap()).unwrap();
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
    let mock = Policy {
        allow_mock: true,
        ..Policy::default()
    };
    if args.iter().any(|a| a == "--fill") {
        return fill(&urls, &mock, &arg).await;
    }
    if args.iter().any(|a| a == "--overwrite") {
        return overwrite(&mock, &arg).await;
    }
    if args.iter().any(|a| a == "--write-records") {
        return write_records(&urls[0], &mock, &arg).await;
    }
    let local = if urls.is_empty() {
        Some(
            Cluster::start_with(nodes, |cfg| {
                // merod's Raft timing, not the tests' faster one.
                cfg.raft = calimero_log::Config::default();
                cfg.refresh_rotate_after = calimero_node::api::REFRESH_ROTATE_AFTER;
                cfg.sys_read_lease = lease;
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
        let load = Load::start(on_leader, &app);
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
            let load = Load::start(clients, &app);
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
        println!("{report:#}");
        if let Some(out) = arg("--out") {
            std::fs::write(&out, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
        }
        std::process::exit(0);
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
    if let Some(out) = arg("--out") {
        let report = json!({
            "nodes": urls.len(),
            "sysReadLeaseMs": lease.as_millis() as u64,
            "rows": rows,
            "writes": throughput,
        });
        std::fs::write(&out, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
        println!("wrote {out}");
    }
    std::process::exit(0);
}
