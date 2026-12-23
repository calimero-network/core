//! 1, 16 and 64 clients on one kv app of a running dev cluster, and what the nodes' processes spent:
//! `one_app --urls URL,.. --pids PID,.. --kv kv.wasm --out FILE.json`. Every client goes to the
//! app's leader. Each load runs 2 s unmeasured, then [`SECS`] seconds.

#![allow(clippy::unwrap_used, reason = "a bench's panic is its report")]

use std::sync::Arc;
use std::time::{Duration, Instant};

use calimero_client::{Client, Policy};
use calimero_identity::testing::SoftAuthenticator;
use serde_json::{from_value, json, Value};

const SECS: u64 = 20;
const WARM: Duration = Duration::from_secs(2);
const TICKS: f64 = 100.0; // USER_HZ, what /proc counts CPU time in

/// CPU seconds, minor and major page faults of the processes so far.
fn spent(pids: &[String]) -> [f64; 3] {
    let mut out = [0.0; 3];
    for pid in pids {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let fields: Vec<&str> = stat.rsplit_once(") ").unwrap().1.split(' ').collect();
        let n = |i: usize| fields[i].parse::<f64>().unwrap();
        out[0] += (n(11) + n(12)) / TICKS;
        out[1] += n(7);
        out[2] += n(9);
    }
    out
}

/// What every client of a load repeats, with values of 1 KB.
#[derive(Clone, Copy)]
enum Op {
    Get,
    Set,
    /// One call, so one log entry, that writes 32 keys.
    SetMany,
}

async fn load(clients: &[Arc<Client>], app: &str, op: Op, pids: &[String]) -> Value {
    let from = Instant::now() + WARM;
    let until = from + Duration::from_secs(SECS);
    let workers: Vec<_> = (clients.iter().cloned().enumerate())
        .map(|(w, c)| {
            let app = app.to_owned();
            tokio::spawn(async move {
                let (mut times, mut errors, mut i) = (Vec::new(), 0_u64, 0_u64);
                while Instant::now() < until {
                    i += 1;
                    let at = Instant::now();
                    let answer = match op {
                        Op::Get => {
                            let args = json!({ "key": format!("w{w}-0") });
                            let sent = c.apps().view(&app, "get", Some(args), None, None);
                            sent.await.map(drop)
                        }
                        Op::Set => {
                            let key = format!("w{w}-{}", i % 64);
                            let args = json!({ "key": key, "value": "v".repeat(1024) });
                            let sent = c.apps().call(&app, "set", Some(args), None, None, None);
                            sent.await.map(drop)
                        }
                        Op::SetMany => {
                            let args = Some(json!({ "n": 32, "size": 1024 }));
                            let sent = c.apps().call(&app, "fillQuiet", args, None, None, None);
                            sent.await.map(drop)
                        }
                    };
                    if let Err(e) = answer {
                        if errors == 0 {
                            eprintln!("client {w}: {e}");
                        }
                        errors += 1;
                    } else if at >= from {
                        times.push(at.elapsed().as_secs_f64() * 1e3);
                    }
                }
                (times, errors)
            })
        })
        .collect();
    tokio::time::sleep_until(from.into()).await;
    let before = spent(pids);
    tokio::time::sleep_until(until.into()).await;
    let after = spent(pids);
    let (mut times, mut errors) = (Vec::new(), 0);
    for w in workers {
        let (t, e) = w.await.unwrap();
        times.extend(t);
        errors += e;
    }
    times.sort_by(f64::total_cmp);
    assert!(!times.is_empty(), "no call was answered");
    let calls = times.len() as f64;
    let at = |p: f64| times[((calls - 1.0) * p).round() as usize];
    json!({
        "callsPerSecond": calls / SECS as f64,
        "p50Ms": at(0.5),
        "p99Ms": at(0.99),
        "cpuUsPerCall": (after[0] - before[0]) * 1e6 / calls,
        "minorFaultsPerCall": (after[1] - before[1]) / calls,
        "majorFaults": after[2] - before[2],
        "errors": errors,
    })
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| {
        let at = args.iter().position(|a| a == name).expect(name);
        args[at + 1].clone()
    };
    let list = |name: &str| -> Vec<String> { arg(name).split(',').map(str::to_owned).collect() };
    let (urls, pids) = (list("--urls"), list("--pids"));
    let policy = Policy {
        allow_mock: true,
        ..Policy::default()
    };
    let owner = Client::connect(&urls[0], policy.clone()).unwrap();
    let mut passkey = SoftAuthenticator::new("localhost", "http://localhost:3000");
    let _signed = owner.sign_up(&mut passkey, "bench").await.unwrap();
    let wasm = std::fs::read(arg("--kv")).unwrap();
    let bundle = owner.packages().bundle_put(wasm).await.unwrap().hash;
    let new = from_value(json!({ "name": "kv", "bundle": bundle })).unwrap();
    let app = owner.apps().create(new).await.unwrap().app_id;

    let session = owner.session().await.unwrap();
    let mut clients = Vec::new();
    for i in 0..64 {
        let c = Client::connect(&urls[i % urls.len()], policy.clone()).unwrap();
        c.use_session(session.clone()).await;
        c.follow_leaders(true);
        let first = json!({ "key": format!("w{i}-0"), "value": "v".repeat(1024) });
        let sent = c.apps().call(&app, "set", Some(first), None, None, None);
        let _answer = sent.await.unwrap();
        clients.push(Arc::new(c));
    }
    let report = json!({
        "64 writers": load(&clients, &app, Op::Set, &pids).await,
        "64 readers": load(&clients, &app, Op::Get, &pids).await,
        "1 writer": load(&clients[..1], &app, Op::Set, &pids).await,
        "16 readers": load(&clients[..16], &app, Op::Get, &pids).await,
        "16 writers": load(&clients[..16], &app, Op::Set, &pids).await,
        "16 writers of 32 keys": load(&clients[..16], &app, Op::SetMany, &pids).await,
    });
    std::fs::write(arg("--out"), report.to_string()).unwrap();
}
