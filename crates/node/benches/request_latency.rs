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
//! - each of the app requests sent to the app's leader node and to a follower;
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

    println!(
        "{} node(s), system read lease {} ms, app leader node {}, follower node {}",
        urls.len(),
        lease.as_millis(),
        leader + 1,
        follower + 1
    );
    println!("| request | p50 ms | p90 ms | p99 ms | errors |");
    println!("|---|---|---|---|---|");
    let mut rows = Vec::new();
    for (where_, c) in [("leader", &on_leader), ("follower", &on_follower)] {
        if urls.len() == 1 && where_ == "follower" {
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
    // Strong views under concurrency (temporary, for measuring shared read rounds).
    let readers: Vec<usize> = arg("--readers")
        .unwrap_or_else(|| "1,16,64".to_owned())
        .split(',')
        .map(|c| c.parse().unwrap())
        .collect();
    println!();
    println!("| node | readers | views/s | p50 ms | p99 ms | errors |");
    println!("|---|---|---|---|---|---|");
    for (name, node) in [("leader", leader), ("follower", follower)] {
        for &n in &readers {
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let mut workers = Vec::new();
            for _ in 0..n {
                let c = at(node).await;
                let app = app.clone();
                let stop = std::sync::Arc::clone(&stop);
                workers.push(tokio::spawn(async move {
                    let (mut times, mut errors) = (Vec::new(), 0_usize);
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        let t = Instant::now();
                        let ok = c
                            .apps()
                            .view(
                                &app,
                                "get",
                                Some(json!({ "key": "k" })),
                                Some(ViewsRequestConsistency::Strong),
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
            println!(
                "| {name} | {n} | {:.0} | {:.2} | {:.2} | {errors} |",
                all.len() as f64 / measured,
                pct(&all, 0.5),
                pct(&all, 0.99)
            );
        }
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
