//! bench BIN KV_WASM WORKDIR PORT SECS OUT.json LEASE_MS CASE : merod processes, one run of a case.
//! CASE clients: 3 nodes, reads and writes by 1 and by 64 clients, `--app-read-lease auto`.
//! CASE: calls (as clients, then calls from app to app and actions) | stuck (5 nodes, one organization without a majority
//! beside healthy ones) | kill (3 nodes, the leader of an organization killed under load) |
//! timers1, timersN (3 nodes, 1,000 apps whose timers are due together, in one organization or in
//! 1,000; KV_WASM is then the fixture with `every("10s")`).
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use calimero_client::types::ViewsRequestConsistency::Strong;
use calimero_client::{Client, Policy};
use calimero_identity::testing::SoftAuthenticator;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};

const OPS: &str = "opsrv2raft0000000000000000000000";

fn operator() -> SigningKey {
    SigningKey::from_bytes(&[9; 32])
}

struct Nodes(Vec<Child>);
impl Drop for Nodes {
    fn drop(&mut self) {
        for c in &mut self.0 {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}
impl Nodes {
    fn signal(&self, i: usize, sig: &str) {
        let pid = self.0[i].id().to_string();
        assert!(Command::new("kill").args([sig, &pid]).status().unwrap().success());
    }
    fn cpu(&self) -> f64 {
        // User and system time, in hundredths of a second; the fields count from after the name.
        let spent = |c: &Child| -> f64 {
            if cfg!(target_os = "macos") {
                // Minutes, then seconds with hundredths.
                let ps = Command::new("ps").args(["-o", "time=", "-p", &c.id().to_string()]).output().unwrap().stdout;
                return String::from_utf8(ps).unwrap().trim().split(':').fold(0.0, |t, part| t * 60.0 + part.parse::<f64>().unwrap());
            }
            let stat = std::fs::read_to_string(format!("/proc/{}/stat", c.id())).unwrap();
            let after = stat.rsplit_once(')').unwrap().1;
            after.split_whitespace().skip(11).take(2).map(|t| t.parse::<f64>().unwrap() / 100.0).sum()
        };
        self.0.iter().map(spent).sum()
    }
}
fn load() -> f64 {
    let told = std::fs::read_to_string("/proc/loadavg")
        .unwrap_or_else(|_| String::from_utf8(Command::new("sysctl").args(["-n", "vm.loadavg"]).output().unwrap().stdout).unwrap());
    told.trim_start_matches("{ ").split_whitespace().next().unwrap().parse().unwrap()
}
fn pct(s: &[f64], p: f64) -> f64 {
    if s.is_empty() { return f64::NAN; }
    s[((s.len() - 1) as f64 * p).round() as usize]
}
async fn get(http: &reqwest::Client, url: String) -> Option<String> {
    http.get(url).header("authorization", format!("Bearer {OPS}")).send().await.ok()?.text().await.ok()
}
/// The rounds counted so far at all nodes: asked of root and of the organizations' groups, and run
/// with the voters of root, the organizations' and the session groups (`show-leases.py`).
const ROUNDS: [(&str, &str); 5] = [("rounds", "calimero_system_read_rounds_total "), ("orgRounds", "bench_org_asked "),
    ("systemVoted", "bench_system_voted "), ("orgVoted", "bench_org_voted "), ("sessionVoted", "bench_session_voted ")];
async fn rounds(http: &reqwest::Client, urls: &[String]) -> [u64; 5] {
    let mut n = [0; 5];
    for u in urls {
        let t = get(http, format!("{u}ops/metrics")).await.unwrap();
        for (n, (_, name)) in n.iter_mut().zip(ROUNDS) {
            *n += t.lines().find_map(|l| l.strip_prefix(name)).unwrap().trim().parse::<u64>().unwrap();
        }
    }
    n
}
/// Adds to `row` the rounds between two counts, each divided by `per`.
fn add_rounds(row: &mut Value, from: [u64; 5], to: [u64; 5], per: f64) {
    for (i, (name, _)) in ROUNDS.iter().enumerate() { row[*name] = json!((to[i] - from[i]) as f64 / per); }
}
/// How many organization and session groups the nodes lead, and how many of those hold the lease.
async fn family_leases(c: &Cluster) -> Value {
    let (mut led, mut leased) = (0, 0);
    for u in &c.urls {
        let t = get(&c.http, format!("{u}ops/metrics")).await.unwrap_or_default();
        let of = |name: &str| t.lines().find_map(|l| l.strip_prefix(name)).map_or(0, |n| n.trim().parse::<u64>().unwrap());
        led += of("bench_groups_led ");
        leased += of("bench_groups_leased ");
    }
    json!({"led":led,"leased":leased})
}
async fn leader(http: &reqwest::Client, urls: &[String], app: &str) -> usize {
    for _ in 0..100 {
        for (i, u) in urls.iter().enumerate() {
            let Some(t) = get(http, format!("{u}ops/status")).await else { continue };
            let v: Value = serde_json::from_str(&t).unwrap();
            let gs = v["groups"]["items"].as_array().or(v["groups"].as_array()).or(v["items"].as_array()).cloned().unwrap_or_default();
            if gs.iter().any(|g| g["app"] == app && g["status"]["is_leader"] == true) { return i; }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("no leader of {app}");
}
#[derive(Clone, Copy, PartialEq)]
enum Kind { Read, Write, Sync, Action }

async fn one(c: &Client, k: Kind, app: &str, target: &str, key: &str) -> Result<(), String> {
    let call = |m: &'static str, a: Value| async move {
        c.apps().call(app, m, Some(a), None, None, None).await.map(|r| r.result).map_err(|e| e.to_string())
    };
    match k {
        Kind::Read => c.apps().view(app, "get", Some(json!({"key":"k"})), Some(Strong), None).await.map(drop).map_err(|e| e.to_string()),
        Kind::Write => call("set", json!({"key":key,"value":"v"})).await.map(drop),
        Kind::Sync => call("askRole", json!({"app":target,"account":"none"})).await.map(drop),
        Kind::Action => {
            call("startRole", json!({"key":key})).await?;
            for _ in 0..5000 {
                let r = c.apps().view(app, "enrichment", Some(json!({"key":key})), Some(Strong), None).await.map_err(|e| e.to_string())?;
                if !r.result.is_null() { return Ok(()); }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err("the action never wrote".into())
        }
    }
}

/// The groups node `u` holds: root's, the organizations' and the sessions'.
async fn groups(http: &reqwest::Client, u: &str) -> Vec<Value> {
    let (mut groups, mut page) = (Vec::new(), String::new());
    while let Some(t) = get(http, format!("{u}ops/groups?limit=100{page}")).await {
        let v: Value = serde_json::from_str(&t).unwrap_or_default();
        groups.extend(v["items"].as_array().unwrap_or_else(|| panic!("no page of groups: {t}")).clone());
        let Some(next) = v["next"].as_str() else { break };
        page = format!("&cursor={next}");
    }
    groups
}
fn voters(g: &Value) -> Vec<usize> {
    g["voters"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as usize - 1).collect()
}
fn majority_up(voters: &[usize], down: &[usize]) -> bool {
    voters.iter().filter(|v| !down.contains(v)).count() * 2 > voters.len()
}

/// The leader and voters of organization `org`'s group (root's for none), as a node says that holds it.
async fn placed(http: &reqwest::Client, urls: &[String], org: &str) -> (usize, Vec<usize>) {
    for _ in 0..200 {
        for u in urls {
            let groups = groups(http, u).await;
            let Some(g) = groups.iter().find(|g| g["key"] == org && g["family"] != "session") else { continue };
            if let (Some(leader), v) = (g["leader"].as_u64(), voters(g)) {
                if v.len() >= 3 { return (leader as usize - 1, v); }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("no group of {org}");
}

/// One write as a plain HTTP caller sends it: no retry. The status and code it was refused with.
async fn raw(c: &Client, app: &str, key: &str) -> Result<(), String> { send(c, app, key, "v").await }
async fn send(c: &Client, app: &str, key: &str, value: &str) -> Result<(), String> {
    let req = calimero_client::Request::new(reqwest::Method::POST, format!("apps/{app}/intents"))
        .json(json!({"method":"set","args":{"key":key,"value":value}}));
    match c.transport().json(req).await {
        Ok(_) => Ok(()),
        Err(calimero_client::Error::Api { status, code, .. }) => Err(format!("{status} {code}")),
        Err(_) => Err("no answer".into()),
    }
}

/// How often calls were answered each way, and after how many seconds.
fn answers(seen: Vec<(String, f64)>) -> Value {
    let mut by = std::collections::BTreeMap::<String, Vec<f64>>::new();
    for (answer, secs) in seen { by.entry(answer).or_default().push(secs); }
    by.into_iter().map(|(answer, mut s)| {
        s.sort_by(f64::total_cmp);
        json!({"answer":answer,"calls":s.len(),"p50":pct(&s,0.5),"most":pct(&s,1.0)})
    }).collect()
}

struct Cluster { nodes: Nodes, urls: Vec<String>, http: reqwest::Client, alice: Client, pk: SoftAuthenticator, bundle: String }

fn connect(url: &str) -> Client {
    Client::connect(url, Policy { allow_mock: true, ..Policy::default() }).unwrap()
}

impl Cluster {
    async fn org(&self, name: &str) -> String {
        self.alice.orgs().create(name, None, None).await.unwrap().org_id
    }
    async fn app(&self, name: &str, org: &str) -> String {
        let body = json!({"name":name,"bundle":self.bundle,"org":org});
        self.alice.apps().create(serde_json::from_value(body).unwrap()).await.unwrap().app_id
    }
    async fn at(&self, i: usize) -> Client {
        let c = connect(&self.urls[i]);
        c.use_session(self.alice.session().await.unwrap()).await;
        c
    }
}

async fn start(bin: &str, wasm: &str, dir: &str, port: u16, count: u16, lease: &str) -> Cluster {
    let urls: Vec<String> = (1..=count).map(|i| format!("http://127.0.0.1:{}/", port + i)).collect();
    let peers: Vec<String> = urls.iter().enumerate().map(|(i, u)| format!("{}={u}", i + 1)).collect();
    let mut nodes = Nodes(Vec::new());
    let key: String = operator().verifying_key().as_bytes().iter().map(|b| format!("{b:02x}")).collect();
    for i in 1..=count {
        let d = format!("{dir}/node{i}");
        std::fs::create_dir_all(&d).unwrap();
        let log = std::fs::File::create(format!("{dir}/node{i}.log")).unwrap();
        let mut c = Command::new(bin);
        c.args(["run", "--node-id", &i.to_string(), "--listen", &format!("127.0.0.1:{}", port + i), "--public-url", &urls[i as usize - 1],
            "--data-dir", &d, "--peers", &peers.join(","), "--cluster", "standing", "--dev", "--origins", "http://localhost:5173",
            "--ops-token", OPS, "--operator-key", &key, "--sys-read-lease-ms", lease, "--app-read-lease", "auto"]);
        if i == 1 { c.arg("--bootstrap"); }
        nodes.0.push(c.stdout(Stdio::null()).stderr(log).spawn().unwrap());
    }
    let http = reqwest::Client::new();
    let began = Instant::now();
    loop {
        let mut up = 0;
        for u in &urls {
            if let Some(t) = get(&http, format!("{u}health")).await {
                let v: Value = serde_json::from_str(&t).unwrap_or_default();
                if !v["systemLeader"].is_null() && v["systemLeader"] != false { up += 1; }
            }
        }
        if up == urls.len() { break; }
        assert!(began.elapsed() < Duration::from_secs(60), "no cluster");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let ops = connect(&urls[0]);
    ops.use_api_key(OPS).await;
    let quotas = serde_json::from_value(json!({"maxAppsPerAccount": 5_000, "maxOrgsPerAccount": 5_000})).unwrap();
    ops.ops().quotas_set(quotas, Some(&|m: &[u8]| operator().sign(m).to_bytes().to_vec())).await.unwrap();
    let alice = connect(&urls[0]);
    let mut pk = SoftAuthenticator::new("localhost", "http://localhost:5173");
    alice.sign_up(&mut pk, "alice").await.unwrap();
    let bundle = alice.packages().bundle_put(std::fs::read(wasm).unwrap()).await.unwrap().hash;
    Cluster { nodes, urls, http, alice, pk, bundle }
}

/// One stuck organization beside healthy ones: calls of healthy apps, and the wait before one of
/// their actions has run, before and while the two nodes are stopped.
async fn stuck(c: &mut Cluster, secs: f64) -> Value {
    // Two nodes that stop only this organization: root and the caller's session keep a majority.
    let (root, root_voters) = placed(&c.http, &c.urls, "").await;
    let sessions: Vec<(String, Vec<usize>)> = groups(&c.http, &c.urls[root]).await.iter().filter(|g| g["family"] == "session")
        .map(|g| (g["key"].as_str().unwrap().to_owned(), voters(g))).collect();
    let mut found = None;
    for n in 0..20 {
        let org = c.org(&format!("stuck{n}")).await;
        let held = placed(&c.http, &c.urls, &org).await.1;
        let mut v = held.clone();
        v.retain(|v| *v != root && *v != 0);
        let mut pairs = v.iter().flat_map(|a| v.iter().filter(move |b| a < b).map(move |b| vec![*a, *b]));
        let free = |d: &Vec<usize>| majority_up(&root_voters, d) && sessions.iter().any(|(_, v)| majority_up(v, d));
        if let Some(down) = pairs.find(free) {
            let left = *held.iter().find(|h| !down.contains(h)).unwrap();
            found = Some((org, down, left));
            break;
        }
    }
    let (stuck, down, left) = found.expect("two nodes that stop one organization");
    for n in 0.. {
        assert!(n < 64, "no session in a group that keeps a majority");
        let token = c.alice.sign_in(&mut c.pk).await.unwrap().refresh_token;
        if sessions.iter().any(|(k, v)| majority_up(v, &down) && token.starts_with(&format!("rt_s{k}."))) { break; }
    }
    let stuck_app = c.app("stuck", &stuck).await;
    let mut healthy = Vec::new();
    for n in 0..40 {
        if healthy.len() == 6 { break; }
        let org = c.org(&format!("healthy{n}")).await;
        let (_, v) = placed(&c.http, &c.urls, &org).await;
        if v.iter().filter(|v| down.contains(v)).count() > 1 { continue; }
        let app = c.app(&format!("healthy{n}"), &org).await;
        if !down.contains(&leader(&c.http, &c.urls, &app).await) { healthy.push(app); }
    }
    assert_eq!(healthy.len(), 6, "six healthy organizations");
    let me = c.at(0).await;
    for n in 0..8 { one(&me, Kind::Write, &stuck_app, "", &format!("w{n}")).await.unwrap(); }
    let mut rows = Vec::new();
    for phase in ["all up", "one organization stuck"] {
        let stop = Arc::new(AtomicBool::new(false));
        let mut ws = Vec::new();
        if phase != "all up" {
            for d in &down { c.nodes.signal(*d, "-STOP"); }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        // Others keep asking for the stuck organization too, 16 at a time with 16 KiB each: at the
        // node left that holds it, and at the node everyone else asks.
        let mut noise = Vec::new();
        for (at, name) in [(left, "holder"), (0, "entry")].into_iter().flat_map(|n| [n; 16]) {
            let (asks, app, done) = (c.at(at).await, stuck_app.clone(), stop.clone());
            noise.push((name, tokio::spawn(async move {
                let mut seen = Vec::new();
                while !done.load(Ordering::Relaxed) {
                    let b = Instant::now();
                    let got = send(&asks, &app, "k", &"v".repeat(16 << 10)).await.map_or_else(|e| e, |()| "200".into());
                    seen.push((got, b.elapsed().as_secs_f64()));
                }
                seen
            })));
        }
        for (w, app) in healthy.iter().enumerate() {
            let (me, app, stop) = (c.at(0).await, app.clone(), stop.clone());
            ws.push(tokio::spawn(async move {
                let (mut t, mut refused, mut i) = (Vec::new(), 0, 0);
                while !stop.load(Ordering::Relaxed) {
                    i += 1;
                    let b = Instant::now();
                    if raw(&me, &app, &format!("w{w}-{}", i % 64)).await.is_ok() { t.push(b.elapsed().as_secs_f64() * 1e3); } else { refused += 1; }
                }
                (t, refused)
            }));
        }
        let (b, mut acts, mut acts_refused) = (Instant::now(), Vec::new(), 0);
        while b.elapsed().as_secs_f64() < secs {
            let a = Instant::now();
            let done = one(&me, Kind::Action, &healthy[0], "", &format!("{phase}{}", acts.len() + acts_refused)).await;
            if done.is_ok() { acts.push(a.elapsed().as_secs_f64() * 1e3); } else { acts_refused += 1; }
        }
        stop.store(true, Ordering::Relaxed);
        let (mut t, mut refused) = (Vec::new(), 0);
        for w in ws { let (a, r) = w.await.unwrap(); t.extend(a); refused += r; }
        let mut asked = json!({"entryHoldsIt": left == 0});
        for name in ["holder", "entry"] {
            let mut seen = Vec::new();
            for (_, n) in noise.iter_mut().filter(|n| n.0 == name) { seen.extend(n.await.unwrap()); }
            asked[name] = answers(seen);
        }
        t.sort_by(f64::total_cmp);
        acts.sort_by(f64::total_cmp);
        rows.push(json!({"name":phase,"p50":pct(&t,0.5),"p99":pct(&t,0.99),"n":t.len(),"refused":refused,
            "actionP50":pct(&acts,0.5),"actionP99":pct(&acts,0.99),"actions":acts.len(),"actionsRefused":acts_refused,"stuckOrganization":asked,"load":load()}));
    }
    for d in &down { c.nodes.signal(*d, "-CONT"); }
    json!(rows)
}

/// The leader of an organization's group killed under load: what plain HTTP and the client see.
async fn kill(c: &mut Cluster) -> Value {
    let root = placed(&c.http, &c.urls, "").await.0;
    let mut found = None;
    for n in 0..30 {
        let org = c.org(&format!("o{n}")).await;
        let lead = placed(&c.http, &c.urls, &org).await.0;
        let app = c.app(&format!("a{n}"), &org).await;
        // Only the organization's group loses its leader.
        if lead != 0 && lead != root && leader(&c.http, &c.urls, &app).await != lead { found = Some((lead, app)); break; }
    }
    let (lead, app) = found.expect("an organization led apart from its app and root");
    let (began, stop) = (Instant::now(), Arc::new(AtomicBool::new(false)));
    let mut ws = Vec::new();
    for sdk in [false, true] {
        for w in 0..4 {
            let (me, app, stop) = (c.at(0).await, app.clone(), stop.clone());
            ws.push((sdk, tokio::spawn(async move {
                let mut seen = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    let at = began.elapsed().as_secs_f64();
                    // A key of its own, so a refused call that ran after all shows.
                    let key = format!("{sdk}{w}-{}", seen.len());
                    let got = if sdk { one(&me, Kind::Write, &app, "", &key).await } else { raw(&me, &app, &key).await };
                    seen.push((at, began.elapsed().as_secs_f64(), got.err().map(|e| (e, key))));
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                seen
            })));
        }
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    c.nodes.signal(lead, "-KILL");
    let killed = began.elapsed().as_secs_f64();
    tokio::time::sleep(Duration::from_secs(12)).await;
    stop.store(true, Ordering::Relaxed);
    let mut rows = json!({});
    for (sdk, w) in ws {
        let seen = w.await.unwrap();
        let failed: Vec<_> = seen.iter().filter_map(|s| s.2.clone().map(|(e, key)| (e, key, s.1 - s.0))).collect();
        let mut ran = 0;
        for (_, key, _) in &failed {
            let v = c.at(0).await.apps().view(&app, "get", Some(json!({"key":key})), Some(Strong), None).await.unwrap();
            if !v.result.is_null() { ran += 1; }
        }
        // From the kill to the end of the last call it slowed down or failed.
        let back = seen.iter().filter(|s| s.1 > killed && (s.2.is_some() || s.1 - s.0 > 0.2)).map(|s| s.1 - killed).fold(0.0, f64::max);
        let row = json!({"calls":seen.len(),"failed":failed.len(),"failedButRan":ran,"secondsUntilNormal":back,
            "failures":answers(failed.into_iter().map(|(e, _, secs)| (e, secs)).collect())});
        let kind = if sdk { "client" } else { "http" };
        if rows[kind].is_null() { rows[kind] = json!([]); }
        rows[kind].as_array_mut().unwrap().push(row);
    }
    rows
}

/// 1,000 apps whose timers are due together: how late they ran, and calls beside them.
async fn timers(c: &mut Cluster, orgs: usize, secs: f64) -> Value {
    let count: usize = std::env::var("APPS").map_or(1_000, |n| n.parse().unwrap());
    let (mut apps, mut org) = (Vec::new(), String::new());
    for n in 0..count {
        if n * orgs / count != (n.max(1) - 1) * orgs / count || n == 0 { org = c.org(&format!("o{n}")).await; }
        apps.push(c.app(&format!("a{n}"), &org).await);
    }
    let me = c.at(0).await;
    let (r0, c0, b) = (rounds(&c.http, &c.urls).await, c.nodes.cpu(), Instant::now());
    let mut t = Vec::new();
    while b.elapsed().as_secs_f64() < secs {
        let a = Instant::now();
        one(&me, Kind::Write, &apps[t.len() % count], "", "k").await.unwrap();
        t.push(a.elapsed().as_secs_f64() * 1e3);
    }
    let took = b.elapsed().as_secs_f64();
    let (cpu, r1) = ((c.nodes.cpu() - c0) / took, rounds(&c.http, &c.urls).await);
    let (mut late, mut ran) = (Vec::new(), 0);
    for app in apps.iter().step_by(10) {
        let v = me.apps().view(app, "beats", None, Some(Strong), None).await.unwrap().result;
        let int = |b: &Value, k: &str| b[k].as_str().unwrap().parse::<f64>().unwrap();
        for b in v.as_array().unwrap() { ran += 1; late.push(int(b, "at") - int(b, "scheduled")); }
    }
    t.sort_by(f64::total_cmp);
    late.sort_by(f64::total_cmp);
    let mut row = json!({"apps":count,"orgs":orgs,"p50":pct(&t,0.5),"p99":pct(&t,0.99),"cores":cpu,"calls":t.len(),
        "ticksSampled":ran,"lateP50Ms":pct(&late,0.5),"lateP99Ms":pct(&late,0.99),"load":load()});
    add_rounds(&mut row, r0, r1, took);
    row
}

#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (port, secs, out, case) = (a[4].parse::<u16>().unwrap(), a[5].parse::<f64>().unwrap(), &a[6], a[8].as_str());
    let count = if case == "stuck" { 5 } else { 3 };
    let mut c = start(&a[1], &a[2], &a[3], port, count, &a[7]).await;
    let mut lease = Value::Null;
    if case != "stuck" {
        lease = lease_settled(&c).await;
        lease["before"] = family_leases(&c).await;
    }
    let load0 = load();
    let rows = match case {
        "calls" => calls(&c, secs, false).await,
        "clients" => calls(&c, secs, true).await,
        "stuck" => stuck(&mut c, secs).await,
        "kill" => kill(&mut c).await,
        "timers1" => timers(&mut c, 1, secs).await,
        "timersN" => timers(&mut c, 1_000, secs).await,
        other => panic!("no case {other}"),
    };
    if !lease.is_null() { lease["after"] = family_leases(&c).await; }
    std::fs::write(out, json!({"case":case,"lease":a[7],"readLease":lease,"rows":rows,"loadBefore":load0,"loadAfter":load()}).to_string()).unwrap();
}

/// Every kind of call, at the leader and through a follower.
/// Waits until the automatic lease is on at every node, or stays off at all of them where the clock is another.
async fn lease_settled(c: &Cluster) -> Value {
    let source = std::fs::read_to_string("/sys/devices/system/clocksource/clocksource0/current_clocksource").unwrap_or_else(|_| "none".into());
    let (source, began) = (source.trim().to_owned(), Instant::now());
    loop {
        let mut on = 0;
        for u in &c.urls {
            let t = get(&c.http, format!("{u}ops/metrics")).await.unwrap();
            on += t.lines().filter(|l| *l == "calimero_read_lease_on 1").count();
        }
        let waited = began.elapsed().as_secs();
        if source == "tsc" && on == c.urls.len() || source != "tsc" && on == 0 && waited >= 10 {
            return json!({"clockSource":source,"leaseOn":on});
        }
        assert!(waited < 90, "clock source {source}, the lease is on at {on} nodes");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn calls(c: &Cluster, secs: f64, clients: bool) -> Value {
    let Cluster { nodes, urls, http, alice, bundle, .. } = c;
    let mut target = String::new();
    let mut org = Value::Null;
    let mut source = String::new();
    let mut lead = 0;
    for n in 0..16 {
        let mut body = json!({"name":format!("kv{n}"),"bundle":bundle});
        if !org.is_null() { body["org"] = org.clone(); }
        let app = alice.apps().create(serde_json::from_value(body).unwrap()).await.unwrap().app_id;
        let l = leader(http, urls, &app).await;
        if target.is_empty() {
            org = serde_json::to_value(alice.apps().get(&app).await.unwrap()).unwrap()["org"].clone();
            (target, lead) = (app, l);
        } else if l != lead { source = app; break; }
    }
    assert!(!source.is_empty(), "every app has one leader");
    let session = alice.session().await.unwrap();
    one(&alice, Kind::Write, &target, &source, "k").await.unwrap();
    one(&alice, Kind::Sync, &source, &target, "k").await.unwrap();
    let follower = (lead + 1) % 3;
    let mut plan = Vec::new();
    for (k, kn) in [(Kind::Read, "read"), (Kind::Write, "write")] {
        for (at, an) in [(lead, "leader"), (follower, "follower")] {
            for n in [1, 64] { plan.push((format!("{kn}, {an}, {n}"), k, at, n, target.clone(), source.clone())); }
        }
    }
    if !clients {
        plan.push(("synchronous call, 1".into(), Kind::Sync, lead, 1, source.clone(), target.clone()));
        plan.push(("synchronous call, 16".into(), Kind::Sync, lead, 16, source.clone(), target.clone()));
        plan.push(("action, 1".into(), Kind::Action, lead, 1, target.clone(), source.clone()));
    }
    if let Ok(only) = std::env::var("ONLY").map(|o| o.trim().to_owned()) {
        plan.retain(|p| only.is_empty() || p.0 == only);
        assert!(!plan.is_empty(), "no load is named {only}");
    }
    let mut rows = Vec::new();
    for (name, k, at, n, app, other) in plan {
        let (go, stop) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let mut ws = Vec::new();
        for w in 0..n {
            let c = connect(&urls[at]);
            c.use_session(session.clone()).await;
            let (go, stop, app, other, name) = (go.clone(), stop.clone(), app.clone(), other.clone(), name.clone());
            ws.push(tokio::spawn(async move {
                let (mut t, mut errs, mut i) = (Vec::new(), Vec::new(), 0_u64);
                while !stop.load(Ordering::Relaxed) {
                    i += 1;
                    let b = Instant::now();
                    // An action's key is new each time: its result is what ends the wait.
                    let key = if k == Kind::Action { format!("{name}{w}-{i}") } else { format!("w{w}-{}", i % 64) };
                    let r = one(&c, k, &app, &other, &key).await;
                    if go.load(Ordering::Relaxed) {
                        match r { Ok(()) => t.push(b.elapsed().as_secs_f64() * 1e3), Err(e) => errs.push(e) }
                    }
                }
                (t, errs)
            }));
        }
        tokio::time::sleep(Duration::from_millis(700)).await;
        let (r0, c0) = (rounds(http, urls).await, nodes.cpu());
        let b = Instant::now();
        go.store(true, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_secs_f64(secs)).await;
        go.store(false, Ordering::Relaxed);
        let took = b.elapsed().as_secs_f64();
        let (c1, r1) = (nodes.cpu(), rounds(http, urls).await);
        stop.store(true, Ordering::Relaxed);
        let (mut t, mut errs) = (Vec::new(), Vec::new());
        for w in ws { let (a, b) = w.await.unwrap(); t.extend(a); errs.extend(b); }
        t.sort_by(f64::total_cmp);
        let calls = t.len() as f64;
        let mut row = json!({"name":name,"rate":calls/took,"p50":pct(&t,0.5),"p99":pct(&t,0.99),"cpuMs":(c1-c0)*1e3/calls,
            "n":t.len(),"errors":errs.len(),"error":errs.first(),"load":load()});
        add_rounds(&mut row, r0, r1, calls);
        rows.push(row);
    }
    json!(rows)
}
