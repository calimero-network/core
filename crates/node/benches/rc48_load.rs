//! Load on a running dev cluster, as told on stdin: one JSON command a line, each answered with one
//! JSON line. `.github/rc48-bench/drive.py` runs it and measures the nodes from outside.
//!
//! `rc48_load --write-wasm FILE` builds the kv app; `rc48_load --urls U1,U2,U3 --pids P1,P2,P3
//! --wasm FILE --ops-token T` then takes:
//!
//! - `{"do":"apps","count":60}`: creates apps until there are so many, ten values of 1 KB in each
//! - `{"do":"fill","kind":"mixed","keys":1000,"conns":64,"round":0}`: records of an app kind
//!   (`realistic.rs`), a key each; `"kind":"text","size":16384` writes English of that size
//! - `{"do":"load","mode":"get|set","conns":16,"secs":10,"size":1024,"node":0}`
//! - `{"do":"first"}`: one write to each app, one after the other
//! - `{"do":"move","to":[1,2,4],"count":null,"rate":100,"before":10,"after":10,"limit":900}`: the
//!   first app onto these nodes while it is written to at a fixed rate
//!
//! A load's figures are of the calls that end after its first two seconds, and of the CPU the nodes
//! use in that same time. A move's writes count from when they were due.

#![allow(clippy::unwrap_used, reason = "a bench's panic is its report")]

use std::io::BufRead;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::{Client, Policy};
use calimero_identity::testing::SoftAuthenticator;
use futures_util::StreamExt;
use serde_json::{json, Value};

#[path = "../tests/harness/cluster.rs"]
#[allow(dead_code, reason = "shared with the tests")]
mod harness;
#[allow(dead_code, reason = "shared with state_compression")]
mod realistic;

use harness::{kv_wasm, typed, wire, ORIGIN};

const APPS_PER_OWNER: usize = 100; // `Quotas::max_apps_per_account`
const KEYS: usize = 1000; // the keys a load goes over
const KEYS_OF_LARGE: usize = 50; // and when a value is large
const KEYS_OF_MANY: usize = 10; // each app's, when there are many
const LARGE: usize = 32 * 1024;
const EVENT_MAX: usize = 8 * 1024; // a text over this is written by `put`, which emits no event
const TEXTS: usize = 64; // texts of a size, made before a load starts
const SEED: u64 = 7; // fixed: the same records every run
const WARM_UP: Duration = Duration::from_secs(2);
const TICKS_PER_SECOND: f64 = 100.0; // `USER_HZ`

struct Owner {
    client: Arc<Client>,
    org: String,
    bundle: String,
    apps: Vec<String>,
}

struct Bench {
    urls: Vec<String>,
    pids: Vec<u32>,
    wasm: Vec<u8>,
    ops_token: String,
    owners: Vec<Owner>,
}

fn policy() -> Policy {
    Policy {
        allow_mock: true,
        ..Policy::default()
    }
}

/// English of `size` bytes with no character JSON escapes, another for each `seed`.
fn text(size: usize, seed: u64) -> String {
    let mut records = realistic::Records::new("wiki", SEED ^ (seed << 20));
    let mut out = String::with_capacity(size + 4096);
    for i in 0.. {
        if out.len() >= size {
            break;
        }
        let record = records.json(i);
        out.extend(
            record
                .chars()
                .filter(|c| c.is_ascii() && !"\"\\".contains(*c)),
        );
    }
    out.truncate(size);
    out
}

async fn put(c: &Client, app: &str, key: &str, value: &str, event: bool) -> Result<(), String> {
    let args = json!({ "key": key, "value": value });
    let method = if event { "set" } else { "put" };
    (c.apps()
        .call(app, method, Some(args), None, None, None)
        .await)
        .map(drop)
        .map_err(|e| e.to_string())
}

async fn write(c: &Client, app: &str, key: usize, value: &str) -> Result<(), String> {
    let small = value.len() <= EVENT_MAX;
    put(c, app, &format!("key-{key:08}"), value, small).await
}

async fn read(c: &Client, app: &str, key: usize) -> Result<(), String> {
    let args = json!({ "key": format!("key-{key:08}") });
    let strong = Some(ViewsRequestConsistency::Strong);
    let answer = (c.apps().view(app, "get", Some(args), strong, None).await)
        .map(wire)
        .map_err(|e| e.to_string())?;
    if answer.to_string().len() < 100 {
        return Err(format!("no value: {answer}"));
    }
    Ok(())
}

/// Calls, percentiles and failures of `writes`, each its milliseconds or its error.
fn summary(mut ms: Vec<f64>, errors: &[String]) -> Value {
    ms.sort_by(f64::total_cmp);
    let at = |q: f64| (!ms.is_empty()).then(|| ms[((ms.len() - 1) as f64 * q).round() as usize]);
    json!({
        "calls": ms.len(), "p50Ms": at(0.5), "p99Ms": at(0.99), "maxMs": at(1.0),
        "errors": errors.len(), "error": errors.first(),
    })
}

impl Bench {
    /// The CPU seconds the processes `of` used since they began.
    fn cpu_seconds(of: &[u32]) -> f64 {
        let ticks = |pid: &u32| -> f64 {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
            let fields = stat.rsplit_once(") ").unwrap().1.split(' ');
            let used = fields.skip(11).take(2);
            used.map(|t| t.parse::<f64>().unwrap()).sum()
        };
        of.iter().map(ticks).sum::<f64>() / TICKS_PER_SECOND
    }

    /// The nodes' CPU seconds, this program's, and those of the whole machine.
    fn cpu(&self) -> [f64; 3] {
        let stat = std::fs::read_to_string("/proc/stat").unwrap();
        let all = stat.lines().next().unwrap().split_whitespace().skip(1);
        let all: Vec<f64> = all.map(|t| t.parse().unwrap()).collect();
        let (idle, busy) = (all[3] + all[4], all[..8].iter().sum::<f64>());
        [
            Self::cpu_seconds(&self.pids),
            Self::cpu_seconds(&[std::process::id()]),
            (busy - idle) / TICKS_PER_SECOND,
        ]
    }

    async fn owner(&mut self) {
        let n = self.owners.len();
        let client = Client::connect(&self.urls[n % self.urls.len()], policy()).unwrap();
        let mut pk = SoftAuthenticator::new("localhost", ORIGIN);
        let _s = client.sign_up(&mut pk, &format!("owner{n}")).await.unwrap();
        let org = wire(client.orgs().create("Bench", None, None).await.unwrap());
        let stored = client.packages().bundle_put(self.wasm.clone()).await;
        self.owners.push(Owner {
            client: Arc::new(client),
            org: org["orgId"].as_str().unwrap().to_owned(),
            bundle: stored.unwrap().hash,
            apps: Vec::new(),
        });
    }

    fn count(&self) -> usize {
        self.owners.iter().map(|o| o.apps.len()).sum()
    }

    /// `keys` values in each app made.
    async fn apps(&mut self, count: usize, keys: usize) -> Value {
        while self.count() < count {
            if (self.owners.last()).is_none_or(|o| o.apps.len() == APPS_PER_OWNER) {
                self.owner().await;
            }
            let missing = count - self.count();
            let o = self.owners.last_mut().unwrap();
            let from = o.apps.len();
            let made = create(o, from..APPS_PER_OWNER.min(from + missing), keys).await;
            o.apps.extend(made);
        }
        json!({ "apps": self.count(), "first": self.owners[0].apps[0] })
    }

    async fn fill(&self, c: &Value) -> Value {
        let num = |k: &str| usize::try_from(c[k].as_u64().unwrap_or(0)).unwrap();
        let (keys, round, size) = (num("keys"), num("round") as u64, num("size"));
        let kind: Arc<str> = c["kind"].as_str().unwrap().into();
        let (o, began) = (&self.owners[0], Instant::now());
        let next = Arc::new(AtomicUsize::new(0));
        let tasks = (0..num("conns")).map(|_| {
            let (client, app) = (Arc::clone(&o.client), o.apps[0].clone());
            let (next, kind) = (Arc::clone(&next), Arc::clone(&kind));
            tokio::spawn(async move {
                let (mut bytes, mut errors) = (0, Vec::new());
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= keys {
                        return (bytes, errors);
                    }
                    let seed = (round << 40) | i as u64;
                    let value = match &*kind {
                        "text" => text(size, seed),
                        "mixed" => {
                            let app = realistic::APPS[i % realistic::APPS.len()];
                            realistic::Records::new(app, SEED ^ seed).json(i as u64)
                        }
                        app => realistic::Records::new(app, SEED ^ seed).json(i as u64),
                    };
                    let key = format!("k{i:08}");
                    let mut tried = 0;
                    while let Err(e) = put(&client, &app, &key, &value, &*kind != "text").await {
                        tried += 1;
                        if tried == 5 {
                            errors.push(e);
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    bytes += key.len() + value.len();
                }
            })
        });
        let (mut bytes, mut errors) = (0, Vec::new());
        for done in futures_util::future::join_all(tasks.collect::<Vec<_>>()).await {
            let (b, e) = done.unwrap();
            bytes += b;
            errors.extend(e);
        }
        json!({
            "keys": keys, "bytes": bytes, "secs": began.elapsed().as_secs_f64(),
            "errors": errors.len(), "error": errors.first(),
        })
    }

    async fn load(&self, c: &Value) -> Value {
        let num = |k: &str| usize::try_from(c[k].as_u64().unwrap()).unwrap();
        let (conns, size) = (num("conns"), num("size"));
        let reads = c["mode"] == "get";
        let keys = if size > LARGE { KEYS_OF_LARGE } else { KEYS };
        let texts: Arc<Vec<String>> = Arc::new((0..TEXTS as u64).map(|i| text(size, i)).collect());
        let o = &self.owners[0];
        let app = &o.apps[0];
        let fresh = &texts;
        futures_util::stream::iter(0..keys)
            .for_each_concurrent(16, |k| async move {
                write(&o.client, app, k, &fresh[k % TEXTS]).await.unwrap();
            })
            .await;
        let mut clients = Vec::new();
        for _ in 0..conns {
            let client = Client::connect(&self.urls[num("node")], policy()).unwrap();
            client.use_session(o.client.session().await.unwrap()).await;
            let _me = client.auth().me().await.unwrap();
            clients.push(client);
        }
        let next = Arc::new(AtomicUsize::new(0));
        let began = Instant::now();
        let until = WARM_UP + Duration::from_secs(num("secs") as u64);
        let mut workers = Vec::new();
        for client in clients {
            let (next, texts, app) = (Arc::clone(&next), Arc::clone(&texts), app.clone());
            workers.push(tokio::spawn(async move {
                let mut calls: Vec<(f64, f64)> = Vec::new();
                let mut errors: Vec<String> = Vec::new();
                // Past `until` too, so the clients press as hard at the second CPU reading as before.
                while began.elapsed() < until + Duration::from_millis(200) {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let t = Instant::now();
                    let done = if reads {
                        read(&client, &app, i % keys).await
                    } else {
                        write(&client, &app, i % keys, &texts[(i / keys + i) % TEXTS]).await
                    };
                    let ms = t.elapsed().as_secs_f64() * 1e3;
                    match done {
                        Ok(()) => calls.push((began.elapsed().as_secs_f64(), ms)),
                        Err(e) => errors.push(e),
                    }
                }
                (calls, errors)
            }));
        }
        tokio::time::sleep_until((began + WARM_UP).into()).await;
        let (from, before) = (began.elapsed().as_secs_f64(), self.cpu());
        tokio::time::sleep_until((began + until).into()).await;
        let (to, after) = (began.elapsed().as_secs_f64(), self.cpu());
        let [cpu, own, machine] = std::array::from_fn(|i| after[i] - before[i]);
        let (mut ms, mut errors) = (Vec::new(), Vec::new());
        for w in workers {
            let (calls, failed) = w.await.unwrap();
            let counted = calls.iter().filter(|c| c.0 > from && c.0 <= to);
            ms.extend(counted.map(|c| c.1));
            errors.extend(failed);
        }
        let calls = ms.len() as f64;
        let mut out = summary(ms, &errors);
        out["callsPerSecond"] = json!(calls / (to - from));
        out["cpuUsPerCall"] = json!(cpu * 1e6 / calls);
        out["loadCpuUsPerCall"] = json!(own * 1e6 / calls);
        out["cores"] = json!({
            "nodes": cpu / (to - from), "load": own / (to - from), "machine": machine / (to - from),
        });
        out
    }

    async fn first(&self) -> Value {
        let value = text(1024, 1);
        let (mut ms, mut errors) = (Vec::new(), Vec::new());
        for o in &self.owners {
            for app in &o.apps {
                let t = Instant::now();
                match write(&o.client, app, 0, &value).await {
                    Ok(()) => ms.push(t.elapsed().as_secs_f64() * 1e3),
                    Err(e) => errors.push(e),
                }
            }
        }
        summary(ms, &errors)
    }

    /// Whether `app` is on the nodes `to`, with no move of it under way.
    async fn is_on(&self, app: &str, to: &[u64]) -> bool {
        let url = format!("{}/ops/placement", self.urls[0].trim_end_matches('/'));
        let asked = reqwest::Client::new().get(url).bearer_auth(&self.ops_token);
        let Ok(answer) = asked.send().await else {
            return false;
        };
        let Ok(all) = answer.json::<Value>().await else {
            return false;
        };
        let apps = all["apps"].as_array().cloned().unwrap_or_default();
        let Some(row) = apps.iter().find(|a| a["app"] == app) else {
            return false;
        };
        let nodes = row["replicas"].as_array().cloned().unwrap_or_default();
        let mut on: Vec<u64> = nodes.iter().filter_map(Value::as_u64).collect();
        let mut to = to.to_vec();
        on.sort_unstable();
        to.sort_unstable();
        on == to && row["moving"] != true
    }

    /// The first app onto `to`, asked of each node in turn until it is there or `limit` passed:
    /// every refusal, and whether it got there.
    async fn place(&self, to: &[u64], count: Option<u64>, limit: Duration) -> (Vec<String>, bool) {
        let app = &self.owners[0].apps[0];
        let (began, mut refused) = (Instant::now(), Vec::new());
        for url in self.urls.iter().cycle() {
            let ops = Client::connect(url, policy()).unwrap();
            ops.use_api_key(&self.ops_token).await;
            let sign = Some(&harness::operator_sign as &calimero_client::OperatorSigner<'_>);
            let asked = ops.ops().set_replicas(app, to.to_vec(), count, sign);
            match tokio::time::timeout(limit.saturating_sub(began.elapsed()), asked).await {
                Ok(Ok(_)) => {}
                Ok(Err(e)) if e.code() == Some("NOT_LEADER") => {}
                Ok(Err(e)) => refused.push(e.to_string()),
                Err(_) => refused.push("no answer within the limit".to_owned()),
            }
            if self.is_on(app, to).await {
                return (refused, true);
            }
            if began.elapsed() >= limit {
                break;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        (refused, false)
    }

    async fn moved(&self, c: &Value) -> Value {
        let secs = |k: &str| Duration::from_secs(c[k].as_u64().unwrap_or(0));
        let to: Vec<u64> = serde_json::from_value(c["to"].clone()).unwrap();
        let rate = c["rate"].as_u64().unwrap_or(0);
        let ended = Arc::new(AtomicBool::new(false));
        let writer = (rate > 0).then(|| {
            let (client, app) = (
                Arc::clone(&self.owners[0].client),
                self.owners[0].apps[0].clone(),
            );
            let ended = Arc::clone(&ended);
            tokio::spawn(async move {
                let texts: Arc<Vec<String>> =
                    Arc::new((0..TEXTS as u64).map(|i| text(1024, i)).collect());
                let (began, mut writes) = (Instant::now(), Vec::new());
                for i in 0.. {
                    let due = began + Duration::from_secs_f64(i as f64 / rate as f64);
                    tokio::time::sleep_until(due.into()).await;
                    if ended.load(Ordering::Relaxed) {
                        break;
                    }
                    let (client, app, texts) =
                        (Arc::clone(&client), app.clone(), Arc::clone(&texts));
                    writes.push(tokio::spawn(async move {
                        let done = write(&client, &app, i % KEYS, &texts[i % TEXTS]).await;
                        (due, done.map(|()| due.elapsed().as_secs_f64() * 1e3))
                    }));
                }
                let mut out = Vec::new();
                for w in writes {
                    out.push(w.await.unwrap());
                }
                out
            })
        });
        tokio::time::sleep(secs("before")).await;
        let from = Instant::now();
        let (refused, done) = self.place(&to, c["count"].as_u64(), secs("limit")).await;
        let until = Instant::now();
        tokio::time::sleep(secs("after")).await;
        ended.store(true, Ordering::Relaxed);
        let mut out = json!({
            "done": done, "secs": (until - from).as_secs_f64(), "refused": refused,
        });
        if let Some(writer) = writer {
            let writes = writer.await.unwrap();
            for (name, a, b) in [
                ("before", None, Some(from)),
                ("during", Some(from), Some(until)),
                ("after", Some(until), None),
            ] {
                let of = writes
                    .iter()
                    .filter(|(due, _)| a.is_none_or(|a| *due >= a) && b.is_none_or(|b| *due < b));
                let (mut ms, mut errors) = (Vec::new(), Vec::new());
                for (_, done) in of {
                    match done {
                        Ok(took) => ms.push(*took),
                        Err(e) => errors.push(e.clone()),
                    }
                }
                out[name] = summary(ms, &errors);
            }
        }
        out
    }
}

/// Creates `o`'s apps of these numbers, each with `keys` values of 1 KB.
async fn create(o: &Owner, numbers: std::ops::Range<usize>, keys: usize) -> Vec<String> {
    futures_util::stream::iter(numbers)
        .map(|i| async move {
            let body = json!({ "name": format!("kv{i}"), "bundle": o.bundle, "org": o.org });
            let app = o.client.apps().create(typed(body)).await.unwrap().app_id;
            for k in 0..keys {
                let value = text(1024, (i * KEYS_OF_MANY + k) as u64);
                write(&o.client, &app, k, &value).await.unwrap();
            }
            app
        })
        .buffered(8)
        .collect()
        .await
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| {
        let at = args.iter().position(|a| a == name)?;
        args.get(at + 1).cloned()
    };
    if let Some(to) = arg("--write-wasm") {
        std::fs::write(to, kv_wasm()).unwrap();
        return;
    }
    let list = |name: &str| -> Vec<String> {
        let all = arg(name).unwrap();
        all.split(',').map(str::to_owned).collect()
    };
    let mut bench = Bench {
        urls: list("--urls"),
        pids: list("--pids").iter().map(|p| p.parse().unwrap()).collect(),
        wasm: std::fs::read(arg("--wasm").unwrap()).unwrap(),
        ops_token: arg("--ops-token").unwrap(),
        owners: Vec::new(),
    };
    for line in std::io::stdin().lock().lines() {
        let c: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let count = usize::try_from(c["count"].as_u64().unwrap_or(0)).unwrap();
        let answer = match c["do"].as_str().unwrap() {
            "apps" if count == 1 => bench.apps(1, 0).await,
            "apps" => bench.apps(count, KEYS_OF_MANY).await,
            "fill" => bench.fill(&c).await,
            "load" => bench.load(&c).await,
            "first" => bench.first().await,
            "move" => bench.moved(&c).await,
            other => panic!("no command {other}"),
        };
        println!("{answer}");
    }
}
