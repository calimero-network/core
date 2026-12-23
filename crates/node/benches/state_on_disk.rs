//! Bytes on disk per byte of app state the node bills: a cluster of `--nodes` (3 by default)
//! in one process (the real node, sealed channels, mock attestation, the kv fixture,
//! merod's Raft timing), one app, `--keys` keys written with 64 calls in flight, then
//! overwritten `--rewrites` times. A value is a record of `--app` (one of `realistic::APPS`,
//! or `mixed`: all of them in turn) as JSON text, with that app's field names, ids,
//! timestamps and English (`realistic.rs`). After each phase,
//! and again after `--settle-secs`, it prints the app's billed state
//! (`calimero_app_state_bytes`, one replica's key and value bytes) and each node's
//! data directory by top-level entry, so the ratio of the cluster's disk to the
//! billed bytes is the state's amplification.
//!
//! ```text
//! cargo bench -p calimero-node --bench state_on_disk --features testing -- \
//!     [--nodes 3] [--app mixed] [--keys 20000] [--rewrites 2] [--settle-secs 75] \
//!     [--expire-wait-secs 0] [--out FILE.json]
//! ```
//!
//! `--urls URL,URL,...` writes the same rounds to a running cluster instead (started with
//! `--dev`), through a client that follows the app's leader, prints `app ID` once it is
//! created, and writes each round's writes per second, p50 / p99 and value bytes to `--out`;
//! whoever started the nodes measures their disk and CPU. It waits for a line on stdin after
//! `app ID` with `--wait`, so whoever started it can move the app first. With `--fill-mb N` it
//! writes N MB of values instead of the rounds, prints `raising`, writes on until a line comes on
//! stdin, then once more, and reports the writes `before`, `during` and `after`.
//!
//! With `--expire-wait-secs` past the node's idempotency keys' ten minutes
//! (`calimero_node::idempotency::NODE_KEY_TTL_MS`), it then writes a few keys again, so apply
//! expires what aged out, and reports once more: the app's steady state. Last it stops each
//! node and reads its store as `merod inspect` does: each group's log and state, the state's
//! rows by tag (the app's keys, idempotency, events), and the store's files by kind (the WAL,
//! tables, blob files).

#![allow(
    clippy::unwrap_used,
    clippy::print_stdout,
    reason = "a bench's panic is its report, and it prints its measurements"
)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

#[path = "../tests/harness/cluster.rs"]
#[allow(
    dead_code,
    reason = "shared with tests/it/cluster.rs, which uses the parts this bench does not"
)]
mod harness;

use calimero_client::transport::ATTEMPTS;
use harness::{kv_wasm, signed_up, typed, Cluster};

#[allow(
    dead_code,
    reason = "shared with state_compression, which uses the CBOR form"
)]
mod realistic;

const IN_FLIGHT: usize = 64;
/// A write that takes this long is printed with when it was sent (s since the epoch).
const SLOW_WRITE: Duration = Duration::from_secs(1);
/// Writes ended through each entry node since the last count.
static WROTE: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
const SEED: u64 = 7; // fixed: the same records every run

fn du(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_dir() {
        std::fs::read_dir(path)
            .map(|rd| rd.flatten().map(|e| du(&e.path())).sum())
            .unwrap_or(0)
    } else {
        use std::os::unix::fs::MetadataExt as _;
        // Allocated blocks, not the apparent length: what the disk holds.
        meta.blocks() * 512
    }
}

/// This process's CPU seconds so far (user + system): the nodes and the client together; 0
/// where there is no `/proc` (macOS).
fn cpu_secs() -> f64 {
    let Ok(stat) = std::fs::read_to_string("/proc/self/stat") else {
        return 0.0;
    };
    let fields: Vec<&str> = stat.rsplit_once(") ").unwrap().1.split(' ').collect();
    let ticks: f64 = fields[11].parse::<f64>().unwrap() + fields[12].parse::<f64>().unwrap();
    ticks / 100.0
}

/// The files under `dir`, largest first, as "name size" lines.
fn listing(dir: &Path) -> Vec<String> {
    let mut files = Vec::new();
    fn walk(d: &Path, out: &mut Vec<(u64, String)>) {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out)
            } else {
                out.push((du(&p), p.display().to_string()))
            }
        }
    }
    walk(dir, &mut files);
    files.sort_by_key(|a| std::cmp::Reverse(a.0));
    files
        .iter()
        .map(|(b, n)| format!("{:.2} MB {n}", *b as f64 / 1e6))
        .collect()
}

/// The store's files by kind: `wal` (`*.log`), `sst`, `blob`, `other` (MANIFEST, OPTIONS).
fn store_files(dir: &Path) -> BTreeMap<&'static str, u64> {
    let mut out = BTreeMap::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let kind = match name.rsplit_once('.').map(|(_, x)| x) {
            Some("log") => "wal",
            Some("sst") => "sst",
            Some("blob") => "blob",
            _ => "other",
        };
        *out.entry(kind).or_default() += du(&e.path());
    }
    out
}

fn mb(b: u64) -> String {
    format!("{:.2} MB", b as f64 / 1e6)
}

fn breakdown(dir: &Path) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        out.insert(e.file_name().to_string_lossy().into_owned(), du(&e.path()));
    }
    out
}

async fn billed_state(c: &Cluster, app: &str) -> Vec<u64> {
    let http = reqwest::Client::new();
    let mut out = Vec::new();
    for r in c.nodes.iter().flatten() {
        r.node.sample_usage();
        let addr = r.metrics_addr.unwrap();
        let text = http
            .get(format!("http://{addr}/metrics"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let wanted = format!("app=\"{app}\"");
        let v = text
            .lines()
            .filter(|l| l.starts_with("calimero_app_state_bytes{") && l.contains(&wanted))
            .find_map(|l| l.rsplit_once(' ')?.1.parse::<u64>().ok())
            .unwrap_or(0);
        out.push(v);
    }
    out
}

async fn report(c: &Cluster, app: &str, phase: &str, baseline: &[u64]) -> Value {
    let billed = billed_state(c, app).await;
    let billed_max = billed.iter().copied().max().unwrap_or(0);
    let mut nodes = Vec::new();
    let mut total_growth = 0u64;
    for (i, d) in c._dirs.iter().enumerate() {
        let parts = breakdown(d.path());
        let total: u64 = parts.values().sum();
        let growth = total.saturating_sub(baseline[i]);
        total_growth += growth;
        nodes.push(json!({ "node": i + 1, "bytes": total, "growth": growth, "parts": parts }));
    }
    let ratio = if billed_max > 0 {
        total_growth as f64 / billed_max as f64
    } else {
        0.0
    };
    println!(
        "{phase}: billed state {:.2} MB (per replica {:?}); cluster disk growth {:.2} MB; {:.2}x",
        billed_max as f64 / 1e6,
        billed,
        total_growth as f64 / 1e6,
        ratio
    );
    for n in &nodes {
        println!(
            "  node {}: {:.2} MB, growth {:.2} MB, {}",
            n["node"],
            n["bytes"].as_u64().unwrap() as f64 / 1e6,
            n["growth"].as_u64().unwrap() as f64 / 1e6,
            n["parts"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| format!("{k} {:.2} MB", v.as_u64().unwrap() as f64 / 1e6))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    json!({ "phase": phase, "billedBytes": billed_max, "billedPerReplica": billed,
            "clusterDiskGrowth": total_growth, "amplification": ratio, "nodes": nodes })
}

async fn write_all(
    client: Arc<calimero_client::Client>,
    app: &str,
    keys: usize,
    kind: Arc<str>,
    round: usize,
) -> Written {
    write_from(client, app, 0, keys, kind, round, (0, IN_FLIGHT)).await
}

/// Writes key `i`, up to five tries; whether it went through, and its value's bytes.
async fn write_one(
    client: &calimero_client::Client,
    app: &str,
    kind: &str,
    round: usize,
    i: usize,
    entry: usize,
    sent: Instant,
) -> (bool, usize) {
    // A new record of the same kind each round: the billed size stays about put.
    let app_kind = if kind == "mixed" {
        realistic::APPS[i % realistic::APPS.len()]
    } else {
        kind
    };
    let v =
        realistic::Records::new(app_kind, SEED ^ ((round as u64) << 40 | i as u64)).json(i as u64);
    let bytes = v.len();
    let args = json!({ "key": format!("k{i:08}"), "value": v });
    let write = async {
        let mut ok = false;
        for _ in 0..5 {
            if client
                .apps()
                .call(app, "set", Some(args.clone()), None, None, None)
                .await
                .is_ok()
            {
                ok = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let tries = ATTEMPTS.with(|a| std::mem::take(&mut *a.lock().unwrap()));
        (ok, tries)
    };
    let (ok, tries) = ATTEMPTS.scope(Default::default(), write).await;
    let took = sent.elapsed();
    let _n = WROTE[entry].fetch_add(1, Ordering::Relaxed);
    if took >= SLOW_WRITE {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        println!(
            "slow {:.1} {:.1} entry {entry} tries {}",
            (now - took).as_secs_f64(),
            took.as_secs_f64(),
            tries
                .iter()
                .map(|(port, at, long, status)| format!(
                    "{port}:{:.2}+{:.2}={status}",
                    at.duration_since(sent).as_secs_f64(),
                    long.as_secs_f64()
                ))
                .collect::<Vec<_>>()
                .join(",")
        );
    }
    (ok, bytes)
}

/// `rate` writes a second from now until `done`, each sent when it is due however long the ones
/// before it take: when each was due (Unix seconds), what it took from then, and whether it failed.
async fn paced(
    client: Arc<calimero_client::Client>,
    app: &str,
    kind: Arc<str>,
    entry: usize,
    rate: f64,
    done: impl Fn(Duration) -> bool,
) -> Vec<(f64, Duration, bool)> {
    let start = Instant::now();
    let mut tasks = Vec::new();
    while !done(start.elapsed()) {
        let n = tasks.len();
        let due = start + Duration::from_secs_f64(n as f64 / rate);
        tokio::time::sleep_until(due.into()).await;
        let (client, app, kind) = (Arc::clone(&client), app.to_owned(), Arc::clone(&kind));
        tasks.push(tokio::spawn(async move {
            let at = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap();
            let i = entry * 2_000 + n % 2_000;
            let (ok, _) = write_one(&client, &app, &kind, 4 + n / 2_000, i, entry, due).await;
            (at.as_secs_f64(), due.elapsed(), !ok)
        }));
    }
    let mut out = Vec::new();
    for t in tasks {
        out.push(t.await.unwrap());
    }
    out
}

/// Writes the `keys` keys from `first` on.
async fn write_from(
    client: Arc<calimero_client::Client>,
    app: &str,
    first: usize,
    keys: usize,
    kind: Arc<str>,
    round: usize,
    (entry, in_flight): (usize, usize),
) -> Written {
    let next = Arc::new(AtomicUsize::new(first));
    let value_bytes = Arc::new(AtomicUsize::new(0));
    let errors = Arc::new(AtomicUsize::new(0));
    let start = Instant::now();
    let cpu0 = cpu_secs();
    let mut tasks = Vec::new();
    for _ in 0..in_flight {
        let (client, next, errors, kind, app, value_bytes) = (
            Arc::clone(&client),
            Arc::clone(&next),
            Arc::clone(&errors),
            Arc::clone(&kind),
            app.to_owned(),
            Arc::clone(&value_bytes),
        );
        tasks.push(tokio::spawn(async move {
            let mut times = Vec::new();
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= first + keys {
                    break;
                }
                let sent = Instant::now();
                let (ok, bytes) = write_one(&client, &app, &kind, round, i, entry, sent).await;
                let took = sent.elapsed();
                let _ = value_bytes.fetch_add(bytes, Ordering::Relaxed);
                times.push(took);
                if !ok {
                    errors.fetch_add(1, Ordering::Relaxed);
                }
            }
            times
        }));
    }
    let mut times = Vec::new();
    for t in tasks {
        times.extend(t.await.unwrap());
    }
    times.sort();
    let cpu = cpu_secs() - cpu0;
    println!(
        "  process CPU {cpu:.1} s for {keys} writes = {:.2} ms per write",
        cpu / keys as f64 * 1e3
    );
    Written {
        secs: start.elapsed().as_secs_f64(),
        errors: errors.load(Ordering::Relaxed),
        value_bytes: value_bytes.load(Ordering::Relaxed),
        times,
    }
}

/// What one [`write_all`] took: every write's latency, sorted, retries included.
struct Written {
    secs: f64,
    errors: usize,
    value_bytes: usize,
    times: Vec<Duration>,
}

/// The rounds against a running cluster (`--urls`).
async fn against(
    urls: &[String],
    keys: usize,
    kind: Arc<str>,
    rewrites: usize,
    wait: bool,
    fill_mb: usize,
    rate: f64,
    out: &str,
) {
    let policy = calimero_client::Policy {
        allow_mock: true,
        ..calimero_client::Policy::default()
    };
    let client = calimero_client::Client::connect(&urls[0], policy).unwrap();
    // Off, so that each write stays with its entry node: with it on, most go to the leader.
    client.follow_leaders(false);
    let mut pk = calimero_identity::testing::SoftAuthenticator::new("localhost", harness::ORIGIN);
    let _session = client.sign_up(&mut pk, "bench").await.unwrap();
    let bundle = client.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let app = client
        .apps()
        .create(typed(json!({ "name": "state", "bundle": &bundle })))
        .await
        .unwrap()
        .app_id;
    println!("app {app}");
    if wait {
        let _line = std::io::stdin().read_line(&mut String::new()).unwrap();
    }
    let client = Arc::new(client);
    // Unmeasured: the component's first compile, the leader's address, the sessions.
    let _ = write_all(Arc::clone(&client), &app, 500, Arc::clone(&kind), 9).await;
    println!("measuring");
    if fill_mb > 0 {
        let other = Arc::new(client.through(&urls[2]).unwrap());
        let mut report = raised(Arc::clone(&client), other, &app, kind, fill_mb, rate, out).await;
        report["billedBytes"] = json!(billed_now(&client, &app).await);
        std::fs::write(out, report.to_string()).unwrap();
        return;
    }
    let mut rounds = Vec::new();
    for r in 0..=rewrites {
        let w = write_all(Arc::clone(&client), &app, keys, Arc::clone(&kind), r).await;
        let pct =
            |p: f64| w.times[((w.times.len() - 1) as f64 * p).round() as usize].as_secs_f64() * 1e3;
        rounds.push(json!({
            "writes": keys, "seconds": w.secs, "writesPerSecond": keys as f64 / w.secs,
            "p50Ms": pct(0.5), "p99Ms": pct(0.99), "errors": w.errors, "valueBytes": w.value_bytes,
        }));
    }
    let billed = billed_now(&client, &app).await;
    let report = json!({ "app": app, "rounds": rounds, "billedBytes": billed });
    std::fs::write(out, report.to_string()).unwrap();
}

/// What `calimero_app_state_bytes` samples every five minutes, now.
async fn billed_now(client: &calimero_client::Client, app: &str) -> u64 {
    client.apps().storage(app).await.unwrap().bytes
}

/// Fills the app with `fill_mb` MB of values, then writes before, during and after whatever is
/// done to it between `raising` and the next line on stdin.
async fn raised(
    client: Arc<calimero_client::Client>,
    other: Arc<calimero_client::Client>,
    app: &str,
    kind: Arc<str>,
    fill_mb: usize,
    rate: f64,
    out: &str,
) -> Value {
    const CHUNK: usize = 2_000;
    let write = |round| write_all(Arc::clone(&client), app, CHUNK, Arc::clone(&kind), round);
    let figures = |chunks: &[Written]| {
        let mut times: Vec<Duration> = chunks.iter().flat_map(|w| w.times.clone()).collect();
        times.sort();
        let pct =
            |p: f64| times[((times.len() - 1) as f64 * p).round() as usize].as_secs_f64() * 1e3;
        let secs: f64 = chunks.iter().map(|w| w.secs).sum();
        json!({
            "writes": times.len(), "writesPerSecond": times.len() as f64 / secs, "p50Ms": pct(0.5),
            "p99Ms": pct(0.99), "maxMs": pct(1.0),
            "errors": chunks.iter().map(|w| w.errors).sum::<usize>(),
        })
    };
    let mut filled = 0;
    let mut first = 0;
    while filled < fill_mb * 1_000_000 {
        let whole = (0, IN_FLIGHT);
        let w = write_from(
            Arc::clone(&client),
            app,
            first,
            CHUNK,
            Arc::clone(&kind),
            0,
            whole,
        )
        .await;
        assert_eq!(w.errors, 0, "a write failed while filling");
        filled += w.value_bytes;
        first += CHUNK;
    }
    if rate > 0.0 {
        return paced_phases([client, other], app, kind, rate, out, first).await;
    }
    let mut before = Vec::new();
    for round in 1..=3 {
        before.push(write(round).await);
    }
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let told = Arc::clone(&done);
    let _reader = std::thread::spawn(move || {
        let _line = std::io::stdin().read_line(&mut String::new()).unwrap();
        told.store(true, Ordering::Relaxed);
    });
    println!("raising");
    let _counts = tokio::spawn(async {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap();
            let [a, b] = [0, 1].map(|i| WROTE[i].swap(0, Ordering::Relaxed));
            println!("wrote {:.1} {a} {b}", now.as_secs_f64());
        }
    });
    // Each entry writes on its own: one that waits holds up no write of the other.
    let series = |client: &Arc<calimero_client::Client>, entry: usize| {
        let (client, kind, done) = (Arc::clone(client), Arc::clone(&kind), Arc::clone(&done));
        async move {
            let mut out = Vec::new();
            while out.is_empty() || !done.load(Ordering::Relaxed) {
                let half = (entry, IN_FLIGHT / 2);
                let (first, round) = (entry * CHUNK, 4 + out.len());
                let w = write_from(
                    Arc::clone(&client),
                    app,
                    first,
                    CHUNK,
                    Arc::clone(&kind),
                    round,
                    half,
                );
                out.push(w.await);
            }
            out
        }
    };
    let (one, two) = tokio::join!(series(&client, 0), series(&other, 1));
    let entries = [figures(&one), figures(&two)];
    let during: Vec<Written> = one.into_iter().chain(two).collect();
    let mut after = Vec::new();
    for round in 1..=3 {
        after.push(write(1_000 + round).await);
    }
    json!({
        "app": app, "filledBytes": filled, "keys": first,
        "before": figures(&before), "during": figures(&during), "after": figures(&after),
        "throughNode1": entries[0], "throughNode3": entries[1],
    })
}

/// Half of `rate` through each entry for a minute before, during and a minute after what is done to
/// the app between `raising` and the next line on stdin. Every write goes to `out` + `.writes`.
async fn paced_phases(
    clients: [Arc<calimero_client::Client>; 2],
    app: &str,
    kind: Arc<str>,
    rate: f64,
    out: &str,
    keys: usize,
) -> Value {
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut report = json!({ "app": app, "keys": keys, "rate": rate });
    let mut lines = String::new();
    for phase in ["before", "during", "after"] {
        if phase == "during" {
            let told = Arc::clone(&done);
            let _reader = std::thread::spawn(move || {
                let _line = std::io::stdin().read_line(&mut String::new()).unwrap();
                told.store(true, Ordering::Relaxed);
            });
            println!("raising");
        }
        let run = |entry: usize| {
            let done = Arc::clone(&done);
            let over = move |t: Duration| match phase {
                "during" => done.load(Ordering::Relaxed),
                _ => t.as_secs() >= 60,
            };
            let client = Arc::clone(&clients[entry]);
            paced(client, app, Arc::clone(&kind), entry, rate / 2.0, over)
        };
        let (one, two) = tokio::join!(run(0), run(1));
        let mut times = Vec::new();
        let mut errors = 0;
        for (entry, writes) in [one, two].iter().enumerate() {
            for (at, took, failed) in writes {
                let ms = took.as_secs_f64() * 1e3;
                lines += &format!("{phase} {entry} {at:.3} {ms:.1} {failed}\n");
                times.push(ms);
                errors += usize::from(*failed);
            }
        }
        times.sort_by(f64::total_cmp);
        let pct = |p: f64| times[((times.len() - 1) as f64 * p).round() as usize];
        report[phase] = json!({ "writes": times.len(), "p50Ms": pct(0.5), "p99Ms": pct(0.99),
                                "maxMs": pct(1.0), "errors": errors });
    }
    std::fs::write(format!("{out}.writes"), lines).unwrap();
    report
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str, default: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
            .unwrap_or_else(|| default.to_owned())
    };
    let keys: usize = arg("--keys", "20000").parse().unwrap();
    let nodes: u64 = arg("--nodes", "3").parse().unwrap();
    let kind: Arc<str> = arg("--app", "mixed").into();
    let rewrites: usize = arg("--rewrites", "2").parse().unwrap();
    let settle = Duration::from_secs(arg("--settle-secs", "75").parse().unwrap());
    let expire_wait = Duration::from_secs(arg("--expire-wait-secs", "0").parse().unwrap());
    let out = args
        .iter()
        .position(|a| a == "--out")
        .and_then(|i| args.get(i + 1))
        .cloned();
    let urls = arg("--urls", "");
    if !urls.is_empty() {
        let urls: Vec<String> = urls.split(',').map(str::to_owned).collect();
        let wait = args.iter().any(|a| a == "--wait");
        let fill_mb = arg("--fill-mb", "0").parse().unwrap();
        let out = out.expect("--out");
        let rate = arg("--rate", "0").parse().unwrap();
        against(&urls, keys, kind, rewrites, wait, fill_mb, rate, &out).await;
        return;
    }

    let mut c = Cluster::start_with(nodes, |cfg| {
        cfg.raft = calimero_log::Config::default();
        cfg.metrics_listen = Some("127.0.0.1:0".parse().unwrap());
    })
    .await;
    let (owner, _pk) = signed_up(&c, 0, "bench").await;
    let bundle = owner
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .expect("uploads");
    let app = owner
        .apps()
        .create(typed(json!({ "name": "state", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .expect("app");
    let _ = owner
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "warm", "value": "x" })),
            None,
            None,
            None,
        )
        .await
        .expect("answers");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let baseline: Vec<u64> = c._dirs.iter().map(|d| du(d.path())).collect();
    println!(
        "nodes {nodes}, app {kind}, keys {keys}, rewrites {rewrites}; baseline per node {:?} MB",
        baseline
            .iter()
            .map(|b| format!("{:.2}", *b as f64 / 1e6))
            .collect::<Vec<_>>()
    );

    let client = Arc::new(owner);
    let mut phases = Vec::new();
    let Written { secs, errors, .. } =
        write_all(Arc::clone(&client), &app, keys, Arc::clone(&kind), 0).await;
    println!(
        "inserted {keys} keys in {secs:.1} s ({:.0} writes/s), {errors} errors",
        keys as f64 / secs
    );
    phases.push(report(&c, &app, "after insert", &baseline).await);
    for r in 1..=rewrites {
        let Written { secs, errors, .. } =
            write_all(Arc::clone(&client), &app, keys, Arc::clone(&kind), r).await;
        println!("rewrite {r}: {secs:.1} s, {errors} errors");
        phases.push(report(&c, &app, &format!("after rewrite {r}"), &baseline).await);
    }
    println!(
        "settling {} s (snapshots, backups, compaction)",
        settle.as_secs()
    );
    tokio::time::sleep(settle).await;
    phases.push(report(&c, &app, "settled", &baseline).await);
    for (i, d) in c._dirs.iter().enumerate() {
        for sub in ["snapshots", "backups"] {
            let l = listing(&d.path().join(sub));
            println!("node {} {sub}: {} files", i + 1, l.len());
            for line in l.iter().take(12) {
                println!("    {line}");
            }
        }
    }
    let idle0 = cpu_secs();
    tokio::time::sleep(Duration::from_secs(20)).await;
    println!("idle cluster CPU: {:.3} cores", (cpu_secs() - idle0) / 20.0);

    if !expire_wait.is_zero() {
        println!(
            "waiting {} s for idempotency records to age out",
            expire_wait.as_secs()
        );
        tokio::time::sleep(expire_wait).await;
        // Each entry's apply drops at most `EXPIRY_STEP` records: enough entries to drop them all.
        let Written { secs, errors, .. } =
            write_all(Arc::clone(&client), &app, 200, Arc::clone(&kind), 9).await;
        println!("200 writes to expire: {secs:.1} s, {errors} errors");
        tokio::time::sleep(settle).await;
        phases.push(report(&c, &app, "expired", &baseline).await);
    }

    let mut stores = Vec::new();
    for i in 0..c._dirs.len() {
        c.stop(i).await;
    }
    for (i, d) in c._dirs.iter().enumerate() {
        let files = store_files(&calimero_log::store::store_path(d.path()));
        let summary = calimero_node::inspect::inspect(d.path(), None).unwrap();
        println!(
            "node {} store files: {}",
            i + 1,
            files
                .iter()
                .map(|(k, v)| format!("{k} {}", mb(*v)))
                .collect::<Vec<_>>()
                .join(", ")
        );
        for (g, s) in summary["groups"].as_object().unwrap() {
            let n = |f: &str| s[f].as_u64().unwrap_or(0);
            if n("stateRows") + n("logEntries") < 100 {
                continue;
            }
            println!(
                "  group {g}: log {} entries {}, state {} rows {}",
                n("logEntries"),
                mb(n("logBytes")),
                n("stateRows"),
                mb(n("stateBytes"))
            );
            for (tag, v) in s["stateByTag"].as_object().unwrap() {
                println!(
                    "    {tag}: {} rows {}",
                    v[0].as_u64().unwrap(),
                    mb(v[1].as_u64().unwrap())
                );
            }
        }
        println!(
            "  blobs {} ({}), snapshots {:?}",
            summary["blobs"],
            mb(summary["blobBytes"].as_u64().unwrap_or(0)),
            summary["snapshots"]
        );
        stores.push(json!({ "node": i + 1, "files": files, "summary": summary }));
    }

    if let Some(out) = out {
        std::fs::write(
            out,
            serde_json::to_vec_pretty(&json!({
                "nodes": nodes, "app": &*kind, "keys": keys, "rewrites": rewrites, "phases": phases,
                "stores": stores
            }))
            .unwrap(),
        )
        .unwrap();
    }
}
