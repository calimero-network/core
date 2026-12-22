//! `request_latency --event-ring MODE`: one step of the event ring's bench against real `merod`
//! processes (`--urls`), which `.github/event-ring-bench/run.py` starts and calls this for.
//!
//! - `setup --apps N --wasm FILE --state FILE`: an account and N kv apps, kept in the state file;
//! - `write --state FILE --app I --kind KIND --writers W (--n N | --secs S)`: `set` calls back to
//!   back, each value a record of `realistic::APPS`, under a caller's key with `--keyed PREFIX`
//!   (without one the node keeps the call's events for 10 minutes). Prints calls/s, latencies and,
//!   with `--pids`, the CPU those processes spent per call;
//! - `probe --state FILE --app I --kind KIND --n N`: N calls one by one, each one's latency and,
//!   untimed, the bytes of event data the ring holds after it.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use calimero_client::{Client, Policy, Session};
use calimero_identity::testing::SoftAuthenticator;
use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::harness::{typed, ORIGIN};
use crate::pct;

#[allow(dead_code, reason = "shared with the storage benches")]
#[path = "realistic.rs"]
mod realistic;

const WARM_CALLS: usize = 3; // per writer, unmeasured: it learns the app's leader

struct Args(Vec<String>);

impl Args {
    fn get(&self, name: &str) -> Option<&str> {
        let i = self.0.iter().position(|a| a == name)?;
        self.0.get(i + 1).map(String::as_str)
    }
    fn need(&self, name: &str) -> &str {
        self.get(name).unwrap_or_else(|| panic!("{name}"))
    }
    fn num(&self, name: &str, default: usize) -> usize {
        self.get(name).map_or(default, |v| v.parse().unwrap())
    }
}

/// CPU seconds the processes `pids` have used (user and system).
fn cpu_secs(pids: &[&str]) -> f64 {
    let ticks = |pid: &&str| {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let rest = stat.rsplit_once(") ").map_or("", |(_, r)| r);
        let f: Vec<f64> = rest
            .split(' ')
            .skip(11)
            .take(2)
            .flat_map(str::parse)
            .collect();
        f.iter().sum::<f64>()
    };
    pids.iter().map(ticks).sum::<f64>() / 100.0
}

/// The `set` call number `i` of a run: over `keys` keys, a new record each time.
async fn set(c: &Client, app: &str, run: &Run, i: u64) -> Option<u64> {
    let value = realistic::Records::new(&run.kind, run.seed << 40 | i).json(i);
    let args = json!({ "key": format!("k{:06}", i % run.keys), "value": value });
    let key = run.keyed.as_ref().map(|p| format!("{p}-{}-{i}", run.seed));
    let out = c
        .apps()
        .call(app, "set", Some(args), key.as_deref(), None, None)
        .await;
    out.ok()
        .map(|r| serde_json::to_value(r).unwrap()["index"].as_u64().unwrap())
}

struct Run {
    kind: String,
    keyed: Option<String>,
    keys: u64,
    seed: u64,
}

pub async fn main(args: Vec<String>) {
    let args = Args(args);
    let urls: Vec<&str> = args.need("--urls").split(',').collect();
    let connect = |i: usize| {
        let policy = Policy {
            allow_mock: true,
            ..Policy::default()
        };
        Client::connect(urls[i % urls.len()], policy).unwrap()
    };
    let path = args.need("--state");
    if args.need("--event-ring") == "setup" {
        let owner = connect(0);
        let mut pk = SoftAuthenticator::new("localhost", ORIGIN);
        let session = owner.sign_up(&mut pk, "ring").await.unwrap();
        let wasm = std::fs::read(args.need("--wasm")).unwrap();
        let bundle = owner.packages().bundle_put(wasm).await.unwrap().hash;
        let mut apps = Vec::new();
        for i in 0..args.num("--apps", 1) {
            let body = typed(json!({ "name": format!("ring{i}"), "bundle": bundle }));
            apps.push(owner.apps().create(body).await.unwrap().app_id);
        }
        let session = owner.session().await.unwrap_or(session);
        std::fs::write(
            path,
            json!({ "session": session, "apps": apps }).to_string(),
        )
        .unwrap();
        return;
    }

    let mut state: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let first = connect(0);
    first
        .use_session(serde_json::from_value(state["session"].clone()).unwrap())
        .await;
    if let Ok(fresh) = first.refresh().await {
        state["session"] = json!(fresh);
        std::fs::write(path, state.to_string()).unwrap();
    }
    let session: Session = serde_json::from_value(state["session"].clone()).unwrap();
    let app = state["apps"][args.num("--app", 0)]
        .as_str()
        .unwrap()
        .to_owned();
    let run = Arc::new(Run {
        kind: args.need("--kind").to_owned(),
        keyed: args.get("--keyed").map(str::to_owned),
        keys: args.num("--keys", 3_000) as u64,
        seed: args.num("--seed", 1) as u64,
    });
    let out = match args.need("--event-ring") {
        "write" => write(&args, &connect, session, &app, run).await,
        "probe" => {
            let c = connect(0);
            c.use_session(session).await;
            c.follow_leaders(true);
            probe(&c, &app, &run, args.num("--n", 40) as u64).await
        }
        other => panic!("no such mode: {other}"),
    };
    println!("{out}");
}

async fn write(
    args: &Args,
    connect: &impl Fn(usize) -> Client,
    session: Session,
    app: &str,
    run: Arc<Run>,
) -> Value {
    let writers = args.num("--writers", 16);
    let limit = args.get("--n").map_or(u64::MAX, |n| n.parse().unwrap());
    let secs = args.num("--secs", 3_600) as u64;
    let pids: Vec<&str> = args
        .get("--pids")
        .map_or(Vec::new(), |p| p.split(',').collect());
    let next = Arc::new(AtomicU64::new(0));
    let warm_errors = Arc::new(AtomicUsize::new(0));
    let ready = Arc::new(tokio::sync::Barrier::new(writers + 1));
    let go = Arc::new(tokio::sync::Barrier::new(writers + 1));
    let mut tasks = Vec::new();
    for w in 0..writers {
        let c = connect(w);
        c.use_session(session.clone()).await;
        c.follow_leaders(true);
        let (run, app, next) = (Arc::clone(&run), app.to_owned(), Arc::clone(&next));
        let (ready, go, warm_errors) = (
            Arc::clone(&ready),
            Arc::clone(&go),
            Arc::clone(&warm_errors),
        );
        tasks.push(tokio::spawn(async move {
            for i in 0..WARM_CALLS {
                let i = u64::MAX >> 25 ^ (w * WARM_CALLS + i) as u64; // numbers no measured call has
                if set(&c, &app, &run, i).await.is_none() {
                    let _n = warm_errors.fetch_add(1, Ordering::Relaxed);
                }
            }
            let _ready = ready.wait().await;
            let _go = go.wait().await;
            let start = Instant::now();
            let (mut times, mut errors) = (Vec::new(), 0_usize);
            while start.elapsed() < Duration::from_secs(secs) {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= limit {
                    break;
                }
                let at = start.elapsed();
                match set(&c, &app, &run, i).await {
                    Some(_) => times.push((at, start.elapsed() - at)),
                    None => errors += 1,
                }
            }
            (times, errors)
        }));
    }
    let _ready = ready.wait().await;
    let cpu = cpu_secs(&pids);
    let start = Instant::now();
    let _go = go.wait().await;
    let (mut all, mut errors) = (Vec::new(), 0);
    for t in tasks {
        let (times, e) = t.await.unwrap();
        all.extend(times);
        errors += e;
    }
    let took = start.elapsed().as_secs_f64();
    let cpu = cpu_secs(&pids) - cpu;
    let sorted = |within: Duration| {
        let mut t: Vec<Duration> = all
            .iter()
            .filter(|(at, _)| *at < within)
            .map(|x| x.1)
            .collect();
        t.sort();
        t
    };
    let (whole, early) = (sorted(Duration::MAX), sorted(Duration::from_secs(5)));
    json!({
        "writers": writers,
        "calls": all.len(),
        "errors": errors,
        "warmErrors": warm_errors.load(Ordering::Relaxed),
        "seconds": took,
        "callsPerSecond": all.len() as f64 / took,
        "p50Ms": pct(&whole, 0.5),
        "p99Ms": pct(&whole, 0.99),
        "maxMs": pct(&whole, 1.0),
        "first5sP99Ms": pct(&early, 0.99),
        "cpuMsPerCall": cpu / all.len().max(1) as f64 * 1e3,
    })
}

/// The event data the ring holds, read up to entry `last`: its events and their bytes.
async fn ring(c: &Client, app: &str, last: u64) -> (usize, usize) {
    let mut stream = Box::pin(c.events(app, 0).await.unwrap());
    let (mut events, mut bytes) = (0, 0);
    while let Some((id, _, data)) = stream.next().await {
        if id.is_empty() {
            continue; // the reset
        }
        events += 1;
        bytes += data.to_string().len();
        if id.split(':').next().and_then(|i| i.parse().ok()) == Some(last) {
            break;
        }
    }
    (events, bytes)
}

async fn probe(c: &Client, app: &str, run: &Run, n: u64) -> Value {
    let _leader = c.apps().view(app, "len", None, None, None).await;
    let mut calls = Vec::new();
    for i in 0..n {
        let t = Instant::now();
        let index = set(c, app, run, i).await.expect("the call is taken");
        let ms = t.elapsed().as_secs_f64() * 1e3;
        let (events, bytes) = ring(c, app, index).await;
        calls.push(json!({ "ms": ms, "ringEvents": events, "ringDataBytes": bytes }));
    }
    json!({ "calls": calls })
}
