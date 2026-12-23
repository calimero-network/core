//! Loads for `request_latency` on nodes that run as processes of their own (`--urls`,
//! `--pids`): views that answer 200 B to 420 KB (`--answers`), and many apps written to now
//! and then, alone and beside a busy one (`--trickle`). CPU is the node processes' alone.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::{Client, Session};
use serde_json::{json, Value};

use super::harness::typed;
use super::pct;
use super::realistic::Records;

const SIZES: [(&str, usize); 4] = [
    ("200 B", 1),
    ("4 KB", 4_000),
    ("64 KB", 64_000),
    ("420 KB", 420_000),
];

pub struct Rig {
    pub connect: Box<dyn Fn(usize) -> Client + Send + Sync>,
    pub urls: Vec<String>,
    pub session: Session,
    pub pids: Vec<u32>,
    pub ops_token: String,
    pub secs: Duration,
}

type Done = (Vec<Duration>, usize);

fn ticks(path: &str) -> Option<(String, f64)> {
    let stat = std::fs::read_to_string(path).ok()?;
    let (head, tail) = stat.rsplit_once(") ")?;
    let name = head.split_once('(')?.1.trim_end_matches(char::is_numeric);
    let f: Vec<&str> = tail.split(' ').collect();
    let n = f.get(11)?.parse::<f64>().ok()? + f.get(12)?.parse::<f64>().ok()?;
    Some((name.to_owned(), n * 10.0))
}

struct Mark {
    at: Instant,
    cpu_ms: f64,
    threads: BTreeMap<String, f64>,
    counts: BTreeMap<&'static str, f64>,
}

impl Rig {
    async fn client(&self, i: usize) -> Arc<Client> {
        self.client_of(i, &self.session).await
    }

    async fn client_of(&self, i: usize, session: &Session) -> Arc<Client> {
        let c = (self.connect)(i % self.urls.len());
        c.use_session(session.clone()).await;
        Arc::new(c)
    }

    fn cpu_ms(&self) -> f64 {
        let one = |p: &u32| ticks(&format!("/proc/{p}/stat")).map_or(0.0, |t| t.1);
        self.pids.iter().map(one).sum()
    }

    async fn mark(&self) -> Mark {
        let mut threads = BTreeMap::new();
        for p in &self.pids {
            let tasks = std::fs::read_dir(format!("/proc/{p}/task"));
            for t in tasks.into_iter().flatten().flatten() {
                if let Some((name, ms)) = ticks(&format!("{}/stat", t.path().display())) {
                    *threads.entry(name).or_default() += ms;
                }
            }
        }
        let mut counts = BTreeMap::new();
        for url in &self.urls {
            let text = reqwest::Client::new()
                .get(format!("{url}ops/metrics"))
                .bearer_auth(&self.ops_token)
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            for (what, name) in [
                ("walSyncs", "calimero_log_wal_sync_seconds_count "),
                ("syncedWrites", "calimero_log_synced_write_seconds_count "),
                ("appends", "calimero_raft_append_seconds_count "),
            ] {
                let n = text.lines().find_map(|l| l.strip_prefix(name));
                *counts.entry(what).or_default() += n.expect(name).trim().parse::<f64>().unwrap();
            }
            let raft = text.lines().filter(|l| {
                l.starts_with("http_requests_total{") && l.contains("path=\"/internal/raft")
            });
            *counts.entry("raftMessages").or_default() += raft
                .map(|l| l.rsplit(' ').next().unwrap().parse::<f64>().unwrap())
                .sum::<f64>();
        }
        Mark {
            at: Instant::now(),
            cpu_ms: self.cpu_ms(),
            threads,
            counts,
        }
    }
}

/// `f(worker, i)` back to back on `workers` workers for `secs`.
async fn back_to_back<F, Fut>(workers: usize, secs: Duration, f: F) -> Done
where
    F: Fn(usize, u64) -> Fut + Clone + Send + 'static,
    Fut: std::future::Future<Output = bool> + Send,
{
    let end = Instant::now() + secs;
    let tasks = (0..workers).map(|w| {
        let f = f.clone();
        tokio::spawn(async move {
            let (mut times, mut errors) = (Vec::new(), 0);
            for i in 0.. {
                let t = Instant::now();
                if t >= end {
                    break;
                }
                if f(w, i).await {
                    times.push(t.elapsed());
                } else {
                    errors += 1;
                }
            }
            (times, errors)
        })
    });
    gather(tasks.collect()).await
}

async fn gather(tasks: Vec<tokio::task::JoinHandle<Done>>) -> Done {
    let (mut all, mut errors) = (Vec::new(), 0);
    for t in tasks {
        let (times, e) = t.await.unwrap();
        all.extend(times);
        errors += e;
    }
    all.sort();
    (all, errors)
}

fn row(name: &str, (times, errors): &Done, wall: f64, cpu_ms: f64) -> Value {
    let n = times.len().max(1) as f64;
    let row = json!({
        "name": name, "calls": times.len(), "errors": errors, "callsPerSecond": n / wall,
        "p50Ms": pct(times, 0.5), "p99Ms": pct(times, 0.99), "cpuMsPerCall": cpu_ms / n,
    });
    println!("{row}");
    row
}

async fn set(c: &Client, app: &str, i: u64) -> bool {
    let value = "a value of about sixty-four bytes, as a small record holds today";
    set_value(c, app, i, value).await
}

async fn set_value(c: &Client, app: &str, i: u64, value: &str) -> bool {
    let args = json!({ "key": format!("k{}", i % 64), "value": value });
    c.apps()
        .call(app, "set", Some(args), None, None, None)
        .await
        .is_ok()
}

pub async fn answers(rig: &Rig, owner: &Client, app: &str) -> Vec<Value> {
    let mut contacts = vec![json!({
        "id": "0", "name": "Ada Ito", "email": "ada.ito@acme.example", "company": "Acme",
        "phone": "", "stage": "lead", "owner": "", "dealValue": 1200,
        "createdAt": "1760000000000", "updatedAt": "1760000000000", "notes": "",
    })];
    let mut records = Records::new("crm", 7);
    for i in 0..900 {
        let mut c: Value = serde_json::from_str(&records.json(i)).unwrap();
        for at in ["createdAt", "updatedAt"] {
            c[at] = json!(c[at].to_string());
        }
        contacts.push(c);
    }
    contacts.sort_by_key(|c| c["id"].as_str().unwrap().to_owned());
    for batch in contacts.chunks(100) {
        let args = json!({ "contacts": batch });
        let done = owner
            .apps()
            .call(app, "addContacts", Some(args), None, None, None);
        assert!(done.await.is_ok(), "the contacts are stored");
    }
    let sized = |bytes: usize| {
        let mut sum = 0;
        let more = contacts.iter().take_while(|c| {
            sum += c.to_string().len() + 1;
            sum < bytes
        });
        more.count() + 1
    };
    let mut clients = Vec::new();
    for w in 0..16 {
        clients.push(rig.client(w).await);
    }
    let clients = Arc::new(clients);
    let mut rows = Vec::new();
    for (form, method, first) in [
        ("as declared", "contacts", "id"),
        ("canonical", "contactsSorted", "company"),
    ] {
        for (size, bytes) in SIZES {
            let args = json!({ "n": sized(bytes) });
            let view = move |c: Arc<Client>, app: String, args: Value| async move {
                let stale = Some(ViewsRequestConsistency::Stale);
                c.apps().view(&app, method, Some(args), stale, None).await
            };
            // Every node answers it, in the form the row names.
            for c in clients.iter().take(rig.urls.len()) {
                let seen = view(Arc::clone(c), app.to_owned(), args.clone()).await;
                let result = serde_json::to_value(seen.unwrap()).unwrap()["result"].take();
                assert_eq!(result[0].as_object().unwrap().keys().next().unwrap(), first);
                println!("{form}, {size}: {} bytes", result.to_string().len());
            }
            for workers in [1, 16] {
                let load = {
                    let (clients, app, args) = (Arc::clone(&clients), app.to_owned(), args.clone());
                    move |w: usize, _| {
                        let sent = view(Arc::clone(&clients[w]), app.clone(), args.clone());
                        async move { sent.await.is_ok() }
                    }
                };
                let _warm = back_to_back(workers, Duration::from_millis(500), load.clone()).await;
                let (at, cpu) = (Instant::now(), rig.cpu_ms());
                let done = back_to_back(workers, rig.secs, load).await;
                let (wall, cpu) = (at.elapsed().as_secs_f64(), rig.cpu_ms() - cpu);
                let name = format!("{size}, {form}, {workers} client(s)");
                rows.push(row(&name, &done, wall, cpu));
            }
        }
    }
    for workers in [1, 16] {
        let load = {
            let (clients, app) = (Arc::clone(&clients), app.to_owned());
            move |w: usize, i: u64| {
                let (c, app) = (Arc::clone(&clients[w]), app.clone());
                async move { set(&c, &app, i * 16 + w as u64).await }
            }
        };
        let _warm = back_to_back(workers, Duration::from_millis(500), load.clone()).await;
        let (at, cpu) = (Instant::now(), rig.cpu_ms());
        let done = back_to_back(workers, rig.secs, load).await;
        let (wall, cpu) = (at.elapsed().as_secs_f64(), rig.cpu_ms() - cpu);
        rows.push(row(
            &format!("write, {workers} client(s)"),
            &done,
            wall,
            cpu,
        ));
    }
    rows
}

/// Writes to one app, back to back: small ones from 1, 16 and 64 clients, then 15 KB ones (an event, which `set` emits with the value, holds 16 KiB).
pub async fn writes(rig: &Rig, app: &str) -> Vec<Value> {
    let mut clients = Vec::new();
    for w in 0..64 {
        let c = rig.client(w).await;
        c.follow_leaders(true);
        clients.push(c);
    }
    let (clients, mut rows) = (Arc::new(clients), Vec::new());
    for (size, bytes, workers) in [
        ("64 B", 64, 1),
        ("64 B", 64, 16),
        ("64 B", 64, 64),
        ("15 KB", 15_000, 16),
    ] {
        let value: Arc<str> = "v".repeat(bytes).into();
        let load = {
            let (clients, app) = (Arc::clone(&clients), app.to_owned());
            move |w: usize, i: u64| {
                let (c, app, value) = (Arc::clone(&clients[w]), app.clone(), Arc::clone(&value));
                async move { set_value(&c, &app, i * 64 + w as u64, &value).await }
            }
        };
        let _warm = back_to_back(workers, Duration::from_secs(2), load.clone()).await;
        let (at, cpu) = (Instant::now(), rig.cpu_ms());
        let done = back_to_back(workers, rig.secs, load).await;
        let (wall, cpu) = (at.elapsed().as_secs_f64(), rig.cpu_ms() - cpu);
        rows.push(row(
            &format!("write {size}, {workers} client(s)"),
            &done,
            wall,
            cpu,
        ));
    }
    rows
}

async fn read(c: &Client, app: &str) -> bool {
    let strong = Some(ViewsRequestConsistency::Strong);
    let args = json!({ "key": "k0" });
    c.apps()
        .view(app, "get", Some(args), strong, None)
        .await
        .is_ok()
}

async fn trickled(apps: &[(String, Arc<Client>)], period: Duration, secs: Duration) -> Done {
    trickled_with(apps, period, secs, false).await
}

/// Every app written (or read) once per `period`, spread evenly over it, for `secs`.
async fn trickled_with(
    apps: &[(String, Arc<Client>)],
    period: Duration,
    secs: Duration,
    reads: bool,
) -> Done {
    let start = Instant::now();
    let mut tasks = Vec::new();
    for (n, (app, client)) in apps.iter().enumerate() {
        let (app, client) = (app.clone(), Arc::clone(client));
        let first = period.mul_f64(n as f64 / apps.len() as f64);
        tasks.push(tokio::spawn(async move {
            let (mut times, mut errors) = (Vec::new(), 0);
            for i in 0.. {
                let at = first + period * i;
                if at >= secs {
                    break;
                }
                tokio::time::sleep_until((start + at).into()).await;
                let t = Instant::now();
                let ok = if reads {
                    read(&client, &app).await
                } else {
                    set(&client, &app, u64::from(i)).await
                };
                if ok {
                    times.push(t.elapsed());
                } else {
                    errors += 1;
                }
            }
            (times, errors)
        }));
    }
    let done = gather(tasks).await;
    tokio::time::sleep(secs.saturating_sub(start.elapsed())).await;
    done
}

fn since(from: &Mark, to: &Mark, writes: usize, idle: f64, row: &mut Value) {
    let (n, wall) = (writes.max(1) as f64, (to.at - from.at).as_secs_f64());
    row["netCpuMsPerCall"] = json!((to.cpu_ms - from.cpu_ms - idle * wall) / n);
    for (what, count) in &to.counts {
        row[format!("{what}PerCall")] = json!((count - from.counts[what]) / n);
    }
    let threads: BTreeMap<_, _> = (to.threads.iter())
        .map(|(k, v)| {
            (
                k,
                (v - from.threads.get(k).copied().unwrap_or_default()) / n,
            )
        })
        .filter(|(_, v)| *v > 0.01)
        .collect();
    row["threadsMsPerCall"] = json!(threads);
    println!("{row}");
}

/// `owners`: signed in, each with the hash of its bundle; the apps are spread over them.
pub async fn trickle(
    rig: &Rig,
    owners: &[(Client, String)],
    n_apps: usize,
    perf: Option<(String, String)>,
    many: bool,
) -> (f64, Vec<Value>) {
    let mut apps = Vec::new();
    for (o, (owner, bundle)) in owners.iter().enumerate() {
        let session = owner.session().await.unwrap();
        let mut clients = Vec::new();
        for i in 0..rig.urls.len() {
            let c = rig.client_of(i, &session).await;
            c.follow_leaders(true);
            clients.push(c);
        }
        for i in (o..n_apps).step_by(owners.len()) {
            let named = json!({ "name": format!("quiet{i}"), "bundle": bundle });
            let made = owner.apps().create(typed(named)).await.unwrap();
            apps.push((
                made.app_id,
                Arc::clone(&clients[apps.len() % clients.len()]),
            ));
        }
    }
    let warm = Duration::from_secs(if many { 20 } else { 2 });
    for _ in 0..if many { 1 } else { 3 } {
        let _warm = trickled(&apps, warm, warm).await;
    }
    tokio::time::sleep(Duration::from_secs(6)).await;
    let from = rig.mark().await;
    tokio::time::sleep(Duration::from_secs(if many { 90 } else { 12 })).await;
    let to = rig.mark().await;
    let idle = (to.cpu_ms - from.cpu_ms) / (to.at - from.at).as_secs_f64();
    let sent = to.counts["raftMessages"] - from.counts["raftMessages"];
    let mut rows = vec![json!({
        "idleApps": n_apps, "cpuMsPerSecond": idle,
        "raftMessagesPerSecond": sent / (to.at - from.at).as_secs_f64(),
    })];
    println!("{}", rows[0]);
    let loads: &[(u64, bool)] = if many {
        &[(20_000, false)]
    } else {
        &[(5000, false), (5000, true), (3000, false), (1000, false)]
    };
    for &(ms, reads) in loads {
        let period = Duration::from_millis(ms);
        let secs = if many { period } else { rig.secs };
        if !many {
            let _warm = trickled_with(&apps, period, period, reads).await;
        }
        let recording = perf.as_ref().map(|(perf, out)| {
            let pids: Vec<String> = rig.pids.iter().map(u32::to_string).collect();
            std::process::Command::new(perf)
                .args(["record", "-g", "-F", "299", "-o", &format!("{out}.{ms}")])
                .args(["-p", &pids.join(",")])
                .args(["--", "sleep", &rig.secs.as_secs().to_string()])
                .spawn()
                .unwrap()
        });
        let from = rig.mark().await;
        let done = trickled_with(&apps, period, secs, reads).await;
        let to = rig.mark().await;
        let wall = (to.at - from.at).as_secs_f64();
        let what = if reads { "read" } else { "written" };
        let name = format!("{n_apps} apps, each {what} every {ms} ms");
        let mut r = row(&name, &done, wall, to.cpu_ms - from.cpu_ms);
        since(&from, &to, done.0.len(), idle, &mut r);
        rows.push(r);
        if let Some(mut p) = recording {
            let _status = p.wait().unwrap();
        }
    }
    if perf.is_some() || many {
        return (idle, rows);
    }
    let ((hot, client), quiet) = apps.split_first().unwrap();
    let load = {
        let (hot, client) = (hot.clone(), Arc::clone(client));
        move |w: usize, i: u64| {
            let (c, app) = (Arc::clone(&client), hot.clone());
            async move { set(&c, &app, i * 64 + w as u64).await }
        }
    };
    for (name, period) in [
        ("busy app, 64 in flight, alone", None),
        (
            "busy app, 64 in flight, beside",
            Some(Duration::from_secs(1)),
        ),
    ] {
        let _warm = back_to_back(64, Duration::from_secs(1), load.clone()).await;
        let from = rig.mark().await;
        let busy = back_to_back(64, rig.secs / 2, load.clone());
        let (done, others) = match period {
            None => (busy.await, None),
            Some(p) => {
                let (a, b) = tokio::join!(busy, trickled(quiet, p, rig.secs / 2));
                (a, Some(b))
            }
        };
        let to = rig.mark().await;
        let wall = (to.at - from.at).as_secs_f64();
        let writes = done.0.len() + others.as_ref().map_or(0, |o| o.0.len());
        let mut r = row(name, &done, wall, to.cpu_ms - from.cpu_ms);
        since(&from, &to, writes, idle, &mut r);
        rows.push(r);
        if let Some(o) = others {
            rows.push(row("the quiet apps beside it", &o, wall, 0.0));
        }
    }
    (idle, rows)
}
