//! Where a run's time goes, by the parts `calimero_wasm_run_phase_seconds` reports
//! (`store`, `instantiate`, `call`, `finish`), on the kv fixture and, when its crate is
//! given, on Confidential Docs: which per-instance cost dominates a real component, and
//! whether pre-started or pre-initialized instances would pay
//! (https://calimero-network.github.io/core/contribute/testing/#benchmarks-and-cost-gates).
//!
//! The engine's phase observer, the node's metric's own source, records every run. Each
//! workload is a sequence of requests carried on one app's state (a call's diff is applied,
//! as the node's executor applies it), so a call reads what earlier calls wrote. It also
//! splits `instantiate`: instantiating alone, the fuel the component's start code spends
//! there (guest instructions run before the export: what a build-time snapshot would
//! remove), and the component's size, data segments and initial memory.
//!
//!     cargo bench -p calimero-app-engine-wasmtime --bench run_phases
//!     cargo bench -p calimero-app-engine-wasmtime --bench run_phases -- \
//!         --docs <mdma>/products/confidential-docs/docs [--preload 1000] [--runs 400]
//!
//! `--docs` builds that crate (against the core tag its `Cargo.toml` names). The workloads
//! are `products/confidential-docs/bench.py`'s, on a preloaded `fixed` collection with an
//! index on `age`, sent as an API key whose policy allows every field; `find100_hashed`
//! reads 100 documents as a member whose policy hashes `_id` (100 HMAC-SHA256s).
//! Not a criterion bench: it prints one table.

#![allow(
    clippy::unwrap_used,
    clippy::print_stdout,
    clippy::expect_used,
    reason = "a bench's panic is its report, and it prints its measurements"
)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use calimero_app_build::{build_component, build_in_repo_cache};
use calimero_app_engine_wasmtime::{RunPhase, WasmtimeEngine};
use calimero_app_host::{
    Budget, Caller, Directory, Engine, HostCore, Invocation, InvocationKind, OrgRole, Prepared,
    Status,
};
use serde_json::{json, Value};
use wasmparser::{Parser, Payload};

const CACHE_KEY: [u8; 32] = [9; 32];
const PHASES: [RunPhase; 4] = [
    RunPhase::Store,
    RunPhase::Instantiate,
    RunPhase::Call,
    RunPhase::Finish,
];

/// The owner, and one member (`bob`).
struct Org;

impl Directory for Org {
    fn org(&self) -> Option<String> {
        Some("org-1".to_owned())
    }
    fn app_owner(&self) -> String {
        "owner".to_owned()
    }
    fn org_role(&self, account: &str) -> Option<OrgRole> {
        match account {
            "owner" => Some(OrgRole::Owner),
            "bob" => Some(OrgRole::Member),
            _ => None,
        }
    }
    fn in_team(&self, _account: &str, _team: &str) -> bool {
        false
    }
    fn team_exists(&self, _team: &str) -> bool {
        false
    }
    fn orgs_of(&self, account: &str) -> Vec<(String, OrgRole)> {
        self.org_role(account)
            .map(|r| vec![("org-1".to_owned(), r)])
            .unwrap_or_default()
    }
}

type State = Arc<BTreeMap<Vec<u8>, Vec<u8>>>;

/// One app: its prepared component and its state, which calls change.
struct App<'e> {
    engine: &'e WasmtimeEngine,
    prepared: Prepared,
    state: State,
    seq: u64,
}

impl App<'_> {
    fn host(
        &mut self,
        kind: InvocationKind,
        caller: &Caller,
        method: &str,
        args: &Value,
    ) -> HostCore {
        self.seq += 1;
        let inv = Invocation {
            kind,
            method: method.to_owned(),
            args: if args.is_null() {
                Vec::new()
            } else {
                serde_json::to_vec(args).unwrap()
            },
            caller: caller.clone(),
            entry_ts_ms: 1_700_000_000_000 + self.seq,
            id_term: 1,
            id_seq: self.seq,
            seed: [7; 32],
            timer: None,
            compute: None,
        };
        let state: Arc<dyn calimero_app_host::StateView> = Arc::clone(&self.state) as _;
        HostCore::new("app-1", state, self.seq, inv, Arc::new(Org)).unwrap()
    }

    /// Runs one request; a call's diff is applied to the state.
    fn run(&mut self, kind: InvocationKind, caller: &Caller, method: &str, args: &Value) -> Value {
        let host = self.host(kind, caller, method, args);
        let budget = if kind == InvocationKind::View {
            Budget::view()
        } else {
            Budget::call()
        };
        let out = self.engine.invoke(&self.prepared, host, budget);
        assert!(
            matches!(out.status, Status::Ok),
            "{method}: {:?}",
            out.status
        );
        if kind != InvocationKind::View {
            let state = Arc::make_mut(&mut self.state);
            for w in out.diff {
                match w.value {
                    Some(v) => state.insert(w.key, v),
                    None => state.remove(&w.key),
                };
            }
        }
        serde_json::from_slice(&out.result).unwrap_or(Value::Null)
    }
}

/// Every phase of every run since the last `take`.
#[derive(Default)]
struct Recorder(Mutex<Vec<(RunPhase, Duration)>>);

impl Recorder {
    fn take(&self) -> Vec<(RunPhase, Duration)> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v.get(v.len() / 2).copied().unwrap_or_default()
}

fn micros(d: Duration) -> f64 {
    d.as_secs_f64() * 1e6
}

/// Runs `request` `runs` times and prints the median of each phase, in µs.
fn row(rec: &Recorder, name: &str, runs: usize, mut request: impl FnMut(usize)) {
    for i in 0..runs.min(20) {
        request(i); // warm-up
    }
    let _ = rec.take();
    for i in 0..runs {
        request(i);
    }
    let seen = rec.take();
    let mut medians = [Duration::ZERO; 4];
    for (slot, phase) in PHASES.iter().enumerate() {
        medians[slot] = median(
            seen.iter()
                .filter(|(p, _)| p == phase)
                .map(|(_, d)| *d)
                .collect(),
        );
    }
    let total: Duration = medians.iter().sum();
    let per_instance = medians[0] + medians[1] + medians[3];
    println!(
        "| {name:<20} | {:>7.1} | {:>7.1} | {:>8.1} | {:>7.1} | {:>8.1} | {:>5.0}% |",
        micros(medians[0]),
        micros(medians[1]),
        micros(medians[2]),
        micros(medians[3]),
        micros(total),
        100.0 * per_instance.as_secs_f64() / total.as_secs_f64().max(f64::MIN_POSITIVE),
    );
}

fn header(title: &str) {
    println!("\n{title} (median µs per run; per-instance = store + instantiate + finish)\n");
    println!(
        "| workload             |   store | instant |     call |  finish |    total | per-inst |"
    );
    println!(
        "|----------------------|---------|---------|----------|---------|----------|----------|"
    );
}

/// Instantiating alone, and what the component carries into it.
fn split_instantiate(engine: &WasmtimeEngine, app: &mut App<'_>, name: &str, component: &[u8]) {
    let caller = Caller::Account("owner".to_owned());
    let mut times = Vec::new();
    let mut fuel = 0;
    for _ in 0..200 {
        let host = app.host(InvocationKind::View, &caller, "whoami", &Value::Null);
        let (took, spent) = engine.instantiate_only(&app.prepared, host);
        times.push(took);
        fuel = spent;
    }
    let (mut data, mut pages, mut start_fns, mut modules) = (0usize, 0u64, 0usize, 0usize);
    for payload in Parser::new(0).parse_all(component) {
        match payload.unwrap() {
            Payload::ModuleSection { .. } => modules += 1,
            Payload::StartSection { .. } => start_fns += 1,
            Payload::DataSection(section) => {
                for d in section {
                    data += d.unwrap().data.len();
                }
            }
            Payload::MemorySection(section) => {
                for m in section {
                    pages += m.unwrap().initial;
                }
            }
            _ => {}
        }
    }
    println!(
        "{name}: {} KiB component, {modules} core modules, {start_fns} start functions, \
         {} KiB of data segments, {pages} initial memory pages ({} KiB); instantiate alone: \
         median {:.1} µs, start code {fuel} fuel",
        component.len() / 1024,
        data / 1024,
        pages * 64,
        micros(median(times)),
    );
}

fn engine() -> (WasmtimeEngine, tempfile::TempDir, Arc<Recorder>) {
    let cache = tempfile::tempdir().unwrap();
    let engine = WasmtimeEngine::new(cache.path().to_path_buf(), &CACHE_KEY).unwrap();
    let rec = Arc::new(Recorder::default());
    let sink = Arc::clone(&rec);
    engine.observe_phases(Arc::new(move |phase, took| {
        sink.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((phase, took));
    }));
    (engine, cache, rec)
}

fn new_app<'e>(engine: &'e WasmtimeEngine, name: &str, component: &[u8]) -> App<'e> {
    let mut app = App {
        engine,
        prepared: engine.prepare(name, component).unwrap(),
        state: State::default(),
        seq: 0,
    };
    let _ = app.run(
        InvocationKind::Init,
        &Caller::Account("owner".to_owned()),
        "init",
        &Value::Null,
    );
    app
}

fn kv(engine: &WasmtimeEngine, rec: &Recorder, runs: usize) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/fixture-kv");
    let component = build_in_repo_cache(&dir).unwrap().app.component;
    let mut app = new_app(engine, "kv", &component);
    let owner = Caller::Account("owner".to_owned());
    for i in 0..1000 {
        let _ = app.run(
            InvocationKind::Call,
            &owner,
            "set",
            &json!({ "key": format!("k{i}"), "value": "v" }),
        );
    }
    split_instantiate(engine, &mut app, "kv", &component);
    header("kv (apps/fixture-kv), 1,000 keys");
    row(rec, "set", runs, |i| {
        let _ = app.run(
            InvocationKind::Call,
            &owner,
            "set",
            &json!({ "key": format!("k{}", i % 1000), "value": "w" }),
        );
    });
    row(rec, "get", runs, |i| {
        let _ = app.run(
            InvocationKind::View,
            &owner,
            "get",
            &json!({ "key": format!("k{}", i % 1000) }),
        );
    });
}

const REGIONS: [&str; 3] = ["eu", "us", "apac"];

/// One document of `bench.py`'s `doc(i)`, as Extended JSON text.
fn doc(i: usize) -> String {
    json!({
        "_id": i,
        "name": format!("customer-{i:08}"),
        "region": REGIONS[i % 3],
        "age": 18 + i % 70,
        "amount": (i % 10000) as f64 + 0.25,
        "note": format!("order note for {i:08} lorem ipsum"),
    })
    .to_string()
}

fn docs(engine: &WasmtimeEngine, rec: &Recorder, dir: &Path, preload: usize, runs: usize) {
    let target = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("run-phases-guests");
    let started = Instant::now();
    let component = build_component(dir, &target).unwrap().component;
    println!("\nbuilt {} in {:.0?}", dir.display(), started.elapsed());
    let mut app = new_app(engine, "docs", &component);
    let owner = Caller::Account("owner".to_owned());
    let key = Caller::ApiKey {
        key_id: "k1".to_owned(),
        account: "owner".to_owned(),
    };
    let bob = Caller::Account("bob".to_owned());
    let call = |app: &mut App<'_>, who: &Caller, method: &str, args: Value| {
        app.run(InvocationKind::Call, who, method, &args)
    };
    for c in ["orders", "fixed"] {
        let _ = call(
            &mut app,
            &owner,
            "createCollection",
            json!({ "collection": c }),
        );
    }
    let _ = call(
        &mut app,
        &owner,
        "createIndex",
        json!({ "collection": "fixed", "name": "by_age", "path": "age" }),
    );
    let all = json!({ "level": "documents", "write": true, "fields": {
        "_id": "allow", "name": "allow", "region": "allow", "age": "allow",
        "amount": "allow", "note": "allow" } });
    let hashed = json!({ "level": "documents", "fields": {
        "_id": "hash", "name": "allow", "region": "allow", "age": "allow" } });
    for c in ["orders", "fixed"] {
        let _ = call(
            &mut app,
            &owner,
            "setPolicy",
            json!({ "collection": c, "principal": "key:k1", "policy": all }),
        );
    }
    let _ = call(
        &mut app,
        &owner,
        "setPolicy",
        json!({ "collection": "fixed", "principal": "account:bob", "policy": hashed }),
    );
    for batch in (0..preload).collect::<Vec<_>>().chunks(100) {
        let documents: Vec<String> = batch.iter().map(|&i| doc(i)).collect();
        let _ = call(
            &mut app,
            &owner,
            "insert",
            json!({ "collection": "fixed", "documents": documents }),
        );
    }
    let bytes: usize = app.state.iter().map(|(k, v)| k.len() + v.len()).sum();
    split_instantiate(engine, &mut app, "Confidential Docs", &component);
    header(&format!(
        "Confidential Docs, {preload} documents preloaded ({} KiB of state)",
        bytes / 1024
    ));
    let mut next = preload;
    row(rec, "insert1", runs, |_| {
        next += 1;
        let _ = call(
            &mut app,
            &key,
            "insert",
            json!({ "collection": "orders", "documents": [doc(next)] }),
        );
    });
    row(rec, "update1", runs, |i| {
        let _ = call(
            &mut app,
            &key,
            "update",
            json!({ "collection": "fixed", "filter": json!({ "_id": i % preload }).to_string(),
                    "update": "{\"$set\": {\"note\": \"touched\"}}" }),
        );
    });
    let view = |app: &mut App<'_>, who: &Caller, method: &str, args: Value| {
        app.run(InvocationKind::View, who, method, &args)
    };
    row(rec, "whoami", runs, |_| {
        let _ = view(&mut app, &key, "whoami", json!({}));
    });
    row(rec, "find1", runs, |i| {
        let _ = view(
            &mut app,
            &key,
            "find",
            json!({ "collection": "fixed", "filter": json!({ "_id": i % preload }).to_string() }),
        );
    });
    row(rec, "range", runs, |i| {
        let _ = view(
            &mut app,
            &key,
            "find",
            json!({ "collection": "fixed", "filter": json!({ "age": 18 + i % 70 }).to_string() }),
        );
    });
    row(rec, "count", runs, |i| {
        let lo = 18 + i % 60;
        let _ = view(
            &mut app,
            &key,
            "count",
            json!({ "collection": "fixed",
                    "filter": json!({ "age": { "$gte": lo, "$lt": lo + 10 } }).to_string() }),
        );
    });
    let pipeline = json!([
        { "$match": { "age": { "$gte": 80 } } },
        { "$group": { "_id": "$region", "n": { "$sum": 1 }, "total": { "$sum": "$amount" } } },
    ])
    .to_string();
    row(rec, "aggregate", runs.min(100), |_| {
        let _ = view(
            &mut app,
            &key,
            "aggregate",
            json!({ "collection": "fixed", "pipeline": pipeline }),
        );
    });
    row(rec, "find100", runs, |_| {
        let _ = view(
            &mut app,
            &key,
            "find",
            json!({ "collection": "fixed", "filter": "{}", "limit": 100 }),
        );
    });
    row(rec, "find100_hashed", runs, |_| {
        let _ = view(
            &mut app,
            &bob,
            "find",
            json!({ "collection": "fixed", "filter": "{}", "limit": 100 }),
        );
    });
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let flag = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let runs: usize = flag("--runs").map_or(400, |v| v.parse().unwrap());
    let preload: usize = flag("--preload").map_or(1000, |v| v.parse().unwrap());
    let (engine, _cache, rec) = engine();
    kv(&engine, &rec, runs);
    if let Some(dir) = flag("--docs") {
        docs(&engine, &rec, Path::new(&dir), preload, runs);
    }
}
