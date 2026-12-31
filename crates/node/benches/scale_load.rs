//! Many organizations and many people at once, through a cluster in one
//! process: the real node, sealed channels, mock attestation, the kv fixture.
//!
//! Each of `--orgs` organizations gets an owner, its own kv app and an invite;
//! `--users` people sign up with those invites (spread evenly over the
//! organizations and the nodes), then each does what a person in an app does:
//! wait `--think-ms` (jittered), then an action: mostly a write or a read on
//! their organization's app, now and then a session refresh. It reports:
//!
//! - the sign-up phase: sign-ups per second and their latency (a morning rush);
//! - the load phase: actions per second, each kind's p50 / p99 and errors;
//! - the system log's entries per second, the
//!   bound the control plane puts on a cluster's users;
//! - organization writes: every owner sets its organization's metadata back
//!   to back, all organizations at once, for `--org-write-secs` (rate, latency,
//!   the root log's entries per second);
//! - this process's resident memory after the sign-ups and at the end;
//! - the root system state, as measured and projected to `--project-users` people
//!   by copying each real person's records (account, passkey, activity, sessions,
//!   memberships) under new ids: as one JSON document (what the system group wrote
//!   whole at every checkpoint before it kept rows; its size and serialize / parse
//!   times, for comparison) and as the rows it keeps now (their count and size, the
//!   time to write them, to open a system machine on them as a restart does and the
//!   memory that takes, to read an account, and to write a snapshot file of them);
//!   and on node 1, root's rows and what its own snapshot build of them takes;
//! - every system group's state, collection by collection (encoded whole, CBOR).
//! - each node's share of the system family (here only): the tenant and session groups it
//!   holds once placement settles, and the entries it applies per second on root, its tenant
//!   groups and its session groups, so a run at `--cluster-version 1.0.0-rc.40` (every node
//!   holds every organization) and one at the newest (each organization on its voters and its
//!   apps' replicas) can be compared; and this process's CPU (every node together) in each
//!   phase.
//!
//! A refresh exchanges its token in a session group's log only once the token is older than
//! `--refresh-rotate-after-secs` (production's `api::REFRESH_ROTATE_AFTER`, an hour, by
//! default, so a run this short writes nothing); `--refresh-rotate-after-secs 0` makes every
//! refresh exchange its token, which sizes what each session write costs every node.
//!
//! ```text
//! cargo bench -p calimero-node --bench scale_load -- [--orgs 100] [--users 1000] [--nodes 3] \
//!     [--secs 30] [--think-ms 2000] [--refresh-every 20] [--sign-up-concurrency 32] [--sign-up-retries 0] \
//!     [--sys-read-lease-ms 0] [--project-users 100000] [--out FILE.json] [--cluster-version 1.0.0-rc.40] \
//!     [--refresh-rotate-after-secs 3600]
//! ```
//!
//! Every node shares this machine's cores and disk, so the figures are a floor
//! for a cluster of separate machines and say which part gives first, not the
//! rate a real cluster reaches. Builds the kv component `apps/fixture-kv` on
//! first use (see `tests/harness/cluster.rs`).
//!
//! **Against a real cluster**, `--urls` names its nodes and no cluster is
//! started here; the same organizations, people and load are made through
//! the nodes' API (attested and sealed), and what only an in-process node
//! shows (log rates, the root snapshot, memory) is left out of the report:
//!
//! ```text
//! cargo bench -p calimero-node --bench scale_load -- --urls https://n1:2428,https://n2:2428,https://n3:2428 \
//!     --tee-profile PROFILE [--min-release V] [--allow-mock] [--rp-id ID] [--origin URL] \
//!     [--sign-up-invite TOKEN] [--prefix NAME] --orgs 100 --users 1000 --secs 60
//! ```
//!
//! People sign up with soft passkeys (`calimero_identity::testing`), so the
//! cluster must take a sign-up from `--origin` under `--rp-id` (a development
//! or staging cluster); an owner signs up with `--sign-up-invite` when its
//! sign-up is by invite. merod takes 30 sign-ups per node per minute unless
//! started with `--sign-ups-per-minute`; past that a sign-up is refused `429`,
//! which `--sign-up-retries` waits out. Every organization, app and account it makes stays
//! on the cluster, named after `--prefix`.

#![allow(
    clippy::disallowed_methods,
    clippy::unwrap_used,
    reason = "a bench's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use calimero_client::{Client, Measurements, Policy};
use calimero_identity::testing::SoftAuthenticator;
use serde_json::{json, Value};

#[path = "../tests/harness/cluster.rs"]
#[allow(
    dead_code,
    reason = "shared with tests/it/cluster.rs, which uses the parts this bench does not"
)]
mod harness;

use calimero_node::node::FamilyHeld;
use calimero_node::system::SystemState;
use harness::{kv_wasm, typed, wire, Cluster, ORIGIN};

/// Options, from the command line.
struct Opts {
    orgs: usize,
    users: usize,
    nodes: u64,
    secs: Duration,
    think: Duration,
    /// One action in this many is a session refresh (0: none).
    refresh_every: u64,
    sign_up_concurrency: usize,
    sign_up_retries: u32,
    sys_lease: Duration,
    project_users: usize,
    /// How long every organization's owner writes its organization's
    /// metadata back to back, all at once (0: no such phase).
    org_write_secs: Duration,
    out: Option<String>,
    /// A real cluster's nodes; none: start one here.
    urls: Vec<String>,
    allow_mock: bool,
    tee_profiles: Vec<String>,
    min_release: Option<String>,
    rp_id: String,
    origin: String,
    sign_up_invite: Option<String>,
    prefix: String,
    /// Hold the cluster at this cluster version (node 1 advertises it as its newest), e.g.
    /// `1.0.0-rc.40` to measure below `TenantsOnReplicas`; none: the newest.
    cluster_version: Option<String>,
    /// How old a refresh token is before a refresh exchanges it in the log (here only;
    /// zero: every refresh does).
    refresh_rotate_after: Duration,
}

impl Opts {
    fn parse() -> Self {
        let args: Vec<String> = std::env::args().collect();
        let arg = |name: &str| {
            args.iter()
                .position(|a| a == name)
                .and_then(|i| args.get(i + 1))
                .cloned()
        };
        let num = |name: &str, default: u64| {
            arg(name).map_or(default, |s| {
                s.parse()
                    .unwrap_or_else(|_| panic!("{name} is a whole number"))
            })
        };
        Self {
            orgs: num("--orgs", 100) as usize,
            users: num("--users", 1000) as usize,
            nodes: num("--nodes", 3),
            secs: Duration::from_secs(num("--secs", 30)),
            think: Duration::from_millis(num("--think-ms", 2000)),
            refresh_every: num("--refresh-every", 20),
            sign_up_concurrency: num("--sign-up-concurrency", 32) as usize,
            sign_up_retries: num("--sign-up-retries", 0) as u32,
            sys_lease: Duration::from_millis(num("--sys-read-lease-ms", 0)),
            project_users: num("--project-users", 100_000) as usize,
            org_write_secs: Duration::from_secs(num("--org-write-secs", 15)),
            out: arg("--out"),
            urls: arg("--urls")
                .map(|u| u.split(',').map(str::to_owned).collect())
                .unwrap_or_default(),
            allow_mock: args.iter().any(|a| a == "--allow-mock"),
            tee_profiles: arg("--tee-profile")
                .map(|p| p.split(',').map(str::to_owned).collect())
                .unwrap_or_default(),
            min_release: arg("--min-release"),
            rp_id: arg("--rp-id").unwrap_or_else(|| "localhost".to_owned()),
            origin: arg("--origin").unwrap_or_else(|| ORIGIN.to_owned()),
            sign_up_invite: arg("--sign-up-invite"),
            prefix: arg("--prefix").unwrap_or_else(|| {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                format!("scale{now}")
            }),
            cluster_version: arg("--cluster-version"),
            refresh_rotate_after: Duration::from_secs(num(
                "--refresh-rotate-after-secs",
                calimero_node::api::REFRESH_ROTATE_AFTER.as_secs(),
            )),
        }
    }
}

/// The cluster under load: one started here, or a real one's nodes.
struct Target {
    local: Option<Cluster>,
    urls: Vec<String>,
    policy: Policy,
    rp_id: String,
    origin: String,
    sign_up_invite: Option<String>,
    prefix: String,
}

impl Target {
    fn nodes(&self) -> usize {
        self.urls.len()
    }

    fn client(&self, i: usize) -> Client {
        Client::connect(&self.urls[i % self.urls.len()], self.policy.clone()).unwrap()
    }

    fn passkey(&self) -> SoftAuthenticator {
        SoftAuthenticator::new(&self.rp_id, &self.origin)
    }

    /// The system log's last index, as its leader holds it (here only).
    fn system_log(&self) -> Option<u64> {
        let c = self.local.as_ref()?;
        c.nodes.iter().flatten().find_map(|r| {
            let s = r.node.system.status();
            s.is_leader.then(|| s.last_log.unwrap_or(0))
        })
    }

    /// What each node here holds of the system family (`Node::family_held`).
    fn family(&self) -> Vec<FamilyHeld> {
        self.local.as_ref().map_or_else(Vec::new, |c| {
            c.nodes
                .iter()
                .flatten()
                .map(|r| r.node.family_held())
                .collect()
        })
    }

    /// Root's system state (here only).
    fn root(&self) -> Option<SystemState> {
        let c = self.local.as_ref()?;
        c.nodes
            .iter()
            .flatten()
            .next()
            .map(|r| r.node.sys(Clone::clone))
    }
}

/// Each node's share of the system family: the tenant and session groups it holds at the end,
/// and the entries it applied per second on root, its tenant groups and its session groups,
/// during the load phase and during the organization writes. Empty against a real cluster.
fn per_node(
    load: (&[FamilyHeld], &[FamilyHeld], f64),
    writes: (&[FamilyHeld], &[FamilyHeld], f64),
) -> Value {
    let rates = |first: &FamilyHeld, last: &FamilyHeld, secs: f64| {
        let per_sec = |a: u64, b: u64| {
            if secs > 0.0 {
                b.saturating_sub(a) as f64 / secs
            } else {
                0.0
            }
        };
        let root = per_sec(first.root_applied, last.root_applied);
        let tenants = per_sec(first.tenant_applied, last.tenant_applied);
        let sessions = per_sec(first.session_applied, last.session_applied);
        json!({
            "total": root + tenants + sessions,
            "root": root,
            "tenants": tenants,
            "sessions": sessions,
        })
    };
    let nodes: Vec<Value> = writes
        .1
        .iter()
        .enumerate()
        .map(|(i, end)| {
            json!({
                "node": i + 1,
                "tenantGroups": end.tenant_groups,
                "sessionGroups": end.session_groups,
                "appliedPerSecondLoad": rates(&load.0[i], &load.1[i], load.2),
                "appliedPerSecondOrgWrites": rates(&writes.0[i], &writes.1[i], writes.2),
            })
        })
        .collect();
    let mean = |phase: &str, key: &str| {
        nodes
            .iter()
            .filter_map(|n| n[phase][key].as_f64())
            .sum::<f64>()
            / nodes.len().max(1) as f64
    };
    let means = |phase: &str| {
        json!({
            "total": mean(phase, "total"),
            "root": mean(phase, "root"),
            "tenants": mean(phase, "tenants"),
            "sessions": mean(phase, "sessions"),
        })
    };
    json!({
        "meanTenantGroups": nodes.iter().filter_map(|n| n["tenantGroups"].as_f64()).sum::<f64>()
            / nodes.len().max(1) as f64,
        "meanAppliedPerSecondLoad": means("appliedPerSecondLoad"),
        "meanAppliedPerSecondOrgWrites": means("appliedPerSecondOrgWrites"),
        "nodes": nodes,
    })
}

/// This process's CPU time so far (user and system, every thread), in seconds (0 where
/// `/proc` is not there).
fn cpu_secs() -> f64 {
    // Fields 14 and 15 of `/proc/self/stat`, after the command name in parentheses, in
    // clock ticks (100 a second on Linux).
    std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|s| {
            let rest = &s[s.rfind(')')? + 2..];
            let f: Vec<&str> = rest.split_whitespace().collect();
            Some((f.get(11)?.parse::<f64>().ok()? + f.get(12)?.parse::<f64>().ok()?) / 100.0)
        })
        .unwrap_or(0.0)
}

/// This process's relay counters (every node here together): requests relayed to a holder,
/// and fresh reads of an organization a node held no copy of (should stay 0).
fn relay_counts() -> Value {
    let mut text = String::new();
    calimero_node::metrics::render(&mut text);
    let mut relayed = 0_u64;
    let mut fresh_without_copy = 0_u64;
    for line in text.lines() {
        let n = line.rsplit(' ').next().and_then(|v| v.parse::<u64>().ok());
        if line.starts_with("calimero_relayed_requests_total{") {
            relayed += n.unwrap_or(0);
        } else if line.starts_with("calimero_org_fresh_reads_without_copy_total ") {
            fresh_without_copy = n.unwrap_or(0);
        }
    }
    json!({ "relayed": relayed, "freshReadsWithoutCopy": fresh_without_copy })
}

/// Entries per second between two readings, when both were taken.
fn rate(first: Option<u64>, last: Option<u64>, secs: f64) -> Option<f64> {
    Some(last?.saturating_sub(first?) as f64 / secs)
}

/// One organization: its id, its app and the invite its people sign up with.
struct Org {
    id: String,
    owner: Arc<Client>,
    app: String,
    invite: String,
}

/// One kind of action's measurements.
#[derive(Default)]
struct Kind {
    times: Vec<Duration>,
    errors: usize,
    first_error: Option<String>,
}

impl Kind {
    fn add(&mut self, took: Duration, outcome: Result<(), String>) {
        match outcome {
            Ok(()) => self.times.push(took),
            Err(e) => {
                self.errors += 1;
                self.first_error.get_or_insert(e);
            }
        }
    }

    fn merge(&mut self, other: Self) {
        self.times.extend(other.times);
        self.errors += other.errors;
        if self.first_error.is_none() {
            self.first_error = other.first_error;
        }
    }

    fn summary(&mut self, secs: f64) -> Value {
        self.times.sort();
        json!({
            "perSecond": self.times.len() as f64 / secs,
            "ok": self.times.len(),
            "errors": self.errors,
            "p50Ms": pct(&self.times, 0.5),
            "p99Ms": pct(&self.times, 0.99),
            "firstError": self.first_error,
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

/// This process's resident memory, in MiB (0 where `/proc` is not there).
fn rss_mib() -> f64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|kb| kb.parse::<f64>().ok())
        })
        .map_or(0.0, |kb| kb / 1024.0)
}

/// Every system group's checkpoint (`stored::row`, CBOR, as the log writes it), field by
/// field: per group kind (root, the tenant groups, the session groups) the bytes and entries
/// of each top-level collection of `SystemState`, largest first, and the checkpoint's
/// encode and decode times. Measured on one node, which holds every system group.
fn family_breakdown(states: &[(String, SystemState)]) -> Value {
    use std::collections::BTreeMap;
    // kind -> (groups, total bytes, encode ms, decode ms, field -> (bytes, entries))
    type Fields = BTreeMap<String, (usize, usize)>;
    let mut kinds: BTreeMap<String, (usize, usize, f64, f64, Fields)> = BTreeMap::new();
    for (name, state) in states {
        let kind = name.split(':').next().unwrap_or("root").to_owned();
        let t = Instant::now();
        let bytes = calimero_node::stored::row(state).unwrap();
        let encode_ms = t.elapsed().as_secs_f64() * 1e3;
        let t = Instant::now();
        let back: SystemState = calimero_node::stored::read(&bytes).unwrap();
        let decode_ms = t.elapsed().as_secs_f64() * 1e3;
        drop(back);
        let k = kinds.entry(kind).or_default();
        k.0 += 1;
        k.1 += bytes.len();
        k.2 += encode_ms;
        k.3 += decode_ms;
        let value: calimero_cbor::Value = calimero_cbor::from_slice(&bytes).unwrap();
        if let calimero_cbor::Value::Map(fields) = value {
            for (key, v) in fields {
                let field = key.as_text().unwrap_or("?").to_owned();
                let size = calimero_cbor::to_vec(&v).unwrap().len();
                let entries = match &v {
                    calimero_cbor::Value::Map(m) => m.len(),
                    calimero_cbor::Value::Array(a) => a.len(),
                    _ => 1,
                };
                let f = k.4.entry(field).or_default();
                f.0 += size;
                f.1 += entries;
            }
        }
    }
    let mut out = serde_json::Map::new();
    for (kind, (groups, total, enc, dec, fields)) in kinds {
        let mut fields: Vec<(String, (usize, usize))> = fields.into_iter().collect();
        fields.sort_by_key(|f| std::cmp::Reverse(f.1 .0));
        println!(
            "system state, {kind}: {groups} group(s), {:.2} MiB, encode {enc:.1} ms, decode {dec:.1} ms",
            total as f64 / (1024.0 * 1024.0)
        );
        for (f, (bytes, entries)) in fields.iter().take(12) {
            println!(
                "    {f:<28} {:>10.1} KiB {:>6.1}%  {entries} entries",
                *bytes as f64 / 1024.0,
                *bytes as f64 * 100.0 / total.max(1) as f64
            );
        }
        let _ = out.insert(
            kind,
            json!({
                "groups": groups,
                "mib": total as f64 / (1024.0 * 1024.0),
                "encodeMs": enc,
                "decodeMs": dec,
                "fields": fields
                    .iter()
                    .map(|(f, (b, e))| json!({ "field": f, "bytes": b, "entries": e }))
                    .collect::<Vec<_>>(),
            }),
        );
    }
    Value::Object(out)
}

/// What one snapshot of `state` costs: its JSON size, the time to write it
/// and the time to read it back.
fn snapshot_cost(state: &SystemState) -> Value {
    let t = Instant::now();
    let bytes = serde_json::to_vec(state).unwrap();
    let write_ms = t.elapsed().as_secs_f64() * 1e3;
    let t = Instant::now();
    let back: SystemState = serde_json::from_slice(&bytes).unwrap();
    let read_ms = t.elapsed().as_secs_f64() * 1e3;
    drop(back);
    json!({
        "accounts": state.accounts.records.len(),
        "sessions": state.sessions.refresh.len(),
        "mib": bytes.len() as f64 / (1024.0 * 1024.0),
        "writeMs": write_ms,
        "readMs": read_ms,
    })
}

/// A log transport for a store no group runs on: nothing is sent.
struct Nowhere;

impl calimero_log::Transport for Nowhere {
    fn send(
        &self,
        _t: calimero_log::NodeId,
        _a: String,
        _g: calimero_log::GroupId,
        _r: calimero_log::RpcRequest,
    ) -> calimero_log::BoxFuture<Result<calimero_log::RpcResponse, String>> {
        Box::pin(async { Err("no peers".into()) })
    }
}

/// Root's rows on the node that holds them (the system group keeps its state as rows,
/// [storage](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-tables)):
/// how many and how many bytes, and what one snapshot of them costs to build (the group's
/// own build) and weighs.
async fn root_rows_cost(node: &calimero_node::Node) -> Value {
    let state = node.engine.group_state(1);
    let (mut rows, mut bytes) = (0_u64, 0_u64);
    state
        .scan(&[], |k, v| {
            rows += 1;
            bytes += (k.len() + v.len()) as u64;
            Ok(true)
        })
        .unwrap();
    let applied = node.system.applied();
    let t = Instant::now();
    node.system
        .snapshot_through(applied, Duration::from_secs(60))
        .await
        .unwrap();
    let build_ms = t.elapsed().as_secs_f64() * 1e3;
    let file = node
        .engine
        .snapshot_file(1)
        .unwrap()
        .and_then(|(_, _, p)| std::fs::metadata(p).ok())
        .map_or(0, |m| m.len());
    json!({
        "rows": rows,
        "mib": bytes as f64 / (1024.0 * 1024.0),
        "snapshotBuildMs": build_ms,
        "snapshotFileMib": file as f64 / (1024.0 * 1024.0),
    })
}

/// What `state` costs as rows in a store of its own: writing them (as a snapshot install
/// does), opening a system machine on them (what a restart does: the small fields are
/// read, the collections stay on disk) and the memory that takes, reading an account, and
/// a snapshot file of every row (scanned, sealed and written as a build does).
fn rows_cost(state: &SystemState) -> Value {
    use calimero_log::{Machine, StateTx};
    use calimero_node::system::SystemMachine;
    let dir = tempfile::tempdir().unwrap();
    let engine = calimero_log::Engine::open(
        1,
        dir.path(),
        &[9; 32],
        Arc::new(Nowhere),
        calimero_log::Config::default(),
    )
    .unwrap();
    let group = engine.group_state(1);
    let rows = state.to_rows().unwrap();
    let count = rows.len();
    let bytes: usize = rows.iter().map(|(k, v)| k.len() + v.len()).sum();
    let t = Instant::now();
    for chunk in rows.chunks(10_000) {
        let mut tx = StateTx::new(&group);
        for (k, v) in chunk {
            tx.put(k.clone(), v.clone());
        }
        tx.commit().unwrap();
    }
    let write_ms = t.elapsed().as_secs_f64() * 1e3;
    drop(rows);
    let rss_before = rss_mib();
    let t = Instant::now();
    let mut m = SystemMachine::root(String::new());
    m.attach(group.clone());
    let open_ms = t.elapsed().as_secs_f64() * 1e3;
    let open_rss = rss_mib() - rss_before;
    let ids: Vec<String> = state.accounts.records.keys().step_by(97).collect();
    let t = Instant::now();
    let found = ids
        .iter()
        .filter(|id| m.state.accounts.records.get(id.as_str()).is_some())
        .count();
    let read_us = t.elapsed().as_secs_f64() * 1e6 / ids.len().max(1) as f64;
    assert_eq!(found, ids.len());
    let t = Instant::now();
    let mut all = Vec::new();
    group
        .scan(&[], |k, v| {
            all.push((k.to_vec(), v.to_vec()));
            Ok(true)
        })
        .unwrap();
    let path = dir.path().join("bench.snap");
    calimero_log::write_snapshot_file(&[9; 32], 1, "bench", &path, &all).unwrap();
    let snapshot_ms = t.elapsed().as_secs_f64() * 1e3;
    let file = std::fs::metadata(&path).map_or(0, |m| m.len());
    json!({
        "accounts": state.accounts.records.len(),
        "rows": count,
        "mib": bytes as f64 / (1024.0 * 1024.0),
        "writeMs": write_ms,
        "openMs": open_ms,
        "openRssMib": open_rss,
        "accountReadUs": read_us,
        "snapshotMs": snapshot_ms,
        "snapshotFileMib": file as f64 / (1024.0 * 1024.0),
    })
}

/// `state` with each account's records copied `copies` more times under new
/// ids (`<id>~<k>`): the account, its passkeys' credential index, its
/// activity, its sessions and its organization memberships.
fn projected(state: &SystemState, copies: usize) -> SystemState {
    let mut out = state.clone();
    let id = |a: &str, k: usize| format!("{a}~{k}");
    for k in 1..=copies {
        for (a, account) in &state.accounts.records {
            let mut copy = account.clone();
            copy.account_id = id(&a, k);
            for pk in &mut copy.passkeys {
                pk.id = id(&pk.id, k);
            }
            copy.passkey_times = copy
                .passkey_times
                .iter()
                .map(|(c, t)| (id(c, k), t.clone()))
                .collect();
            let _ = out.accounts.records.insert(id(&a, k), copy);
        }
        for (a, log) in &state.accounts.activity {
            let _ = out.accounts.activity.insert(id(&a, k), log.clone());
        }
        for (cred, a) in &state.accounts.credentials {
            let _ = out.accounts.credentials.insert(id(&cred, k), id(&a, k));
        }
        for (hash, rec) in &state.sessions.refresh {
            let mut copy = rec.clone();
            copy.account = id(&rec.account, k);
            copy.session = id(&rec.session, k);
            let _ = out.sessions.refresh.insert(id(&hash, k), copy);
        }
        for (org, o) in &*state.orgs.records {
            let target = out.orgs.records.get_mut(org).unwrap();
            for (a, role) in &o.members {
                let _ = target.members.insert(id(a, k), *role);
            }
            for (a, caps) in &o.capabilities {
                let _ = target.capabilities.insert(id(a, k), *caps);
            }
        }
    }
    out
}

/// A cheap deterministic jitter in [0.5, 1.5) of `d`, per user and step.
fn jitter(d: Duration, user: usize, step: u64) -> Duration {
    let x = (user as u64)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(step.wrapping_mul(0xBF58_476D_1CE4_E5B9));
    let frac = (x >> 11) as f64 / (1_u64 << 53) as f64;
    d.mul_f64(0.5 + frac)
}

/// Organization `o`'s owner signs up on node `node`, makes the organization,
/// its kv app and an invite `uses` people can redeem.
async fn make_org(c: &Target, o: usize, node: usize, uses: usize) -> Org {
    let owner = c.client(node);
    let mut pk = c.passkey();
    let mut tries = 0;
    loop {
        tries += 1;
        let name = format!("{}-owner{o}", c.prefix);
        match owner
            .sign_up_invited(&mut pk, &name, c.sign_up_invite.as_deref())
            .await
        {
            Ok(_) => break,
            Err(e) if tries < 20 => {
                eprintln!("owner {o} sign-up: {e}");
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Err(e) => panic!("owner {o} never signed up: {e}"),
        }
    }
    let org = owner
        .orgs()
        .create(&format!("{} org {o}", c.prefix), None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let bundle = owner
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = owner
        .apps()
        .create(typed(
            json!({ "name": format!("kv{o}"), "bundle": bundle, "org": org }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let invite = owner
        .orgs()
        .invite_create(
            &org,
            typed(json!({ "role": "member", "uses": uses.max(1), "allApps": true })),
            Some(&mut pk),
        )
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    Org {
        id: org,
        owner: Arc::new(owner),
        app,
        invite,
    }
}

/// Person `u` signs up on node `node` with their organization's invite.
/// Person `u` signs up on node `node` with their organization's invite,
/// trying again up to `retries` times, a second apart, while the node is busy
/// (`503`: new sealed sessions capped) or rate-limits sign-ups (`429`).
async fn sign_up(
    c: &Target,
    u: usize,
    node: usize,
    invite: &str,
    retries: u32,
) -> (Client, Result<(), String>) {
    let mut tries = 0;
    loop {
        let client = c.client(node);
        let mut pk = c.passkey();
        let outcome = client
            .sign_up_invited(&mut pk, &format!("{}-user{u}", c.prefix), Some(invite))
            .await
            .map(drop)
            .map_err(|e| e.to_string());
        let busy = outcome
            .as_ref()
            .err()
            .is_some_and(|e| e.starts_with("429") || e.contains("busy") || e.contains("retry"));
        if !busy || tries >= retries {
            return (client, outcome);
        }
        tries += 1;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let o = Opts::parse();
    assert!(
        o.orgs > 0 && o.users >= o.orgs,
        "--users is at least --orgs"
    );
    if o.urls.is_empty() {
        println!(
            "{} organizations, {} people, {} nodes here",
            o.orgs, o.users, o.nodes
        );
    } else {
        println!(
            "{} organizations, {} people, against {}",
            o.orgs,
            o.users,
            o.urls.join(", ")
        );
    }
    let sys_lease = o.sys_lease;
    let held_at = o.cluster_version.clone();
    let refresh_rotate_after = o.refresh_rotate_after;
    let local = if o.urls.is_empty() {
        Some(
            Cluster::start_with(o.nodes, |cfg| {
                // merod's Raft timing, not the tests' faster one.
                cfg.raft = calimero_log::Config::default();
                cfg.refresh_rotate_after = refresh_rotate_after;
                cfg.sys_read_lease = sys_lease;
                cfg.tenant_drop_grace = calimero_node::node::TENANT_DROP_GRACE;
                if cfg.node_id == 1 {
                    if let Some(v) = held_at.as_deref() {
                        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(v));
                    }
                }
            })
            .await,
        )
    } else {
        None
    };
    let policy = Policy {
        allow_mock: local.is_some() || o.allow_mock,
        measurements: if o.tee_profiles.is_empty() {
            Measurements::None
        } else {
            Measurements::Release {
                allowed_profiles: o.tee_profiles.clone(),
                min_version: o.min_release.clone(),
            }
        },
        ..Policy::default()
    };
    let c = Arc::new(Target {
        urls: local
            .as_ref()
            .map_or_else(|| o.urls.clone(), |l| l.urls.clone()),
        local,
        policy,
        rp_id: o.rp_id.clone(),
        origin: o.origin.clone(),
        sign_up_invite: o.sign_up_invite.clone(),
        prefix: o.prefix.clone(),
    });
    let nodes = c.nodes();
    let per_org = o.users.div_ceil(o.orgs);

    // Organizations, a few at a time.
    let started = Instant::now();
    let mut orgs = Vec::with_capacity(o.orgs);
    for chunk in (0..o.orgs).collect::<Vec<_>>().chunks(8) {
        let made = futures_util::future::join_all(
            chunk.iter().map(|i| make_org(&c, *i, *i % nodes, per_org)),
        )
        .await;
        orgs.extend(made);
    }
    let orgs = Arc::new(orgs);
    println!(
        "made {} organizations in {:.1} s",
        orgs.len(),
        started.elapsed().as_secs_f64()
    );

    // The sign-up rush: everyone at once, `sign_up_concurrency` in flight.
    let sys_before = c.system_log();
    let started = Instant::now();
    let sem = Arc::new(tokio::sync::Semaphore::new(o.sign_up_concurrency));
    let mut signing = Vec::with_capacity(o.users);
    for u in 0..o.users {
        let c = Arc::clone(&c);
        let orgs = Arc::clone(&orgs);
        let sem = Arc::clone(&sem);
        let retries = o.sign_up_retries;
        signing.push(tokio::spawn(async move {
            let _permit = sem.acquire().await.unwrap();
            let org = u % orgs.len();
            let t = Instant::now();
            let (client, outcome) = sign_up(&c, u, u % nodes, &orgs[org].invite, retries).await;
            (u, org, client, t.elapsed(), outcome)
        }));
    }
    let mut signups = Kind::default();
    let mut people = Vec::with_capacity(o.users);
    for s in signing {
        let (u, org, client, took, outcome) = s.await.unwrap();
        let ok = outcome.is_ok();
        signups.add(took, outcome);
        if ok {
            people.push((u, org, Arc::new(client)));
        }
    }
    let sign_up_secs = started.elapsed().as_secs_f64();
    let sign_up_sys = rate(sys_before, c.system_log(), sign_up_secs);
    let rss_signed_up = rss_mib();
    let signup_summary = signups.summary(sign_up_secs);
    println!(
        "signed up {} of {} in {sign_up_secs:.1} s: {signup_summary}",
        people.len(),
        o.users
    );

    // The load: every person thinks, then acts, until the end.
    let measuring = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let mut workers = Vec::with_capacity(people.len());
    for (u, org, client) in people.iter().cloned() {
        let app = orgs[org].app.clone();
        let (measuring, stop) = (Arc::clone(&measuring), Arc::clone(&stop));
        let (think, refresh_every) = (o.think, o.refresh_every);
        workers.push(tokio::spawn(async move {
            let (mut writes, mut reads, mut refreshes) =
                (Kind::default(), Kind::default(), Kind::default());
            let mut step = 0_u64;
            // Start spread over one think time, not all at once.
            tokio::time::sleep(jitter(think, u, 0).mul_f64(0.5)).await;
            while !stop.load(Ordering::Relaxed) {
                step += 1;
                let refresh = refresh_every > 0 && step.is_multiple_of(refresh_every);
                let write = step % 2 == 1;
                let key = format!("u{u}-{}", step % 16);
                let t = Instant::now();
                let outcome = if refresh {
                    client.refresh().await.map(drop)
                } else if write {
                    client
                        .apps()
                        .call(
                            &app,
                            "set",
                            Some(json!({ "key": key, "value": "x" })),
                            None,
                            None,
                            None,
                        )
                        .await
                        .map(drop)
                } else {
                    client
                        .apps()
                        .view(&app, "get", Some(json!({ "key": key })), None, None)
                        .await
                        .map(drop)
                }
                .map_err(|e| e.to_string());
                let took = t.elapsed();
                if measuring.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                    let kind = if refresh {
                        &mut refreshes
                    } else if write {
                        &mut writes
                    } else {
                        &mut reads
                    };
                    kind.add(took, outcome);
                }
                tokio::time::sleep(jitter(think, u, step)).await;
            }
            (writes, reads, refreshes)
        }));
    }
    // One think time to ramp up, then measure. Here, first let placement settle: a node not
    // meant to hold an organization drops its copy after `TENANT_DROP_GRACE`.
    if c.local.is_some() {
        tokio::time::sleep(calimero_node::node::TENANT_DROP_GRACE * 3).await;
    }
    tokio::time::sleep(o.think).await;
    let family_first = c.family();
    let sys_first = c.system_log();
    let cpu_first = cpu_secs();
    measuring.store(true, Ordering::Relaxed);
    let started = Instant::now();
    tokio::time::sleep(o.secs).await;
    stop.store(true, Ordering::Relaxed);
    let secs = started.elapsed().as_secs_f64();
    let cpu_load = (cpu_secs() - cpu_first) / secs;
    let sys_rate = rate(sys_first, c.system_log(), secs);
    let family_load = c.family();
    let (mut writes, mut reads, mut refreshes) =
        (Kind::default(), Kind::default(), Kind::default());
    for w in workers {
        let (wr, rd, rf) = w.await.unwrap();
        writes.merge(wr);
        reads.merge(rd);
        refreshes.merge(rf);
    }
    // Organization writes: every owner sets its organization's metadata back
    // to back, all organizations at once. Each lands on its organization's
    // tenant group, so they spread over many logs rather than queue on one.
    let family_before_org_writes = c.family();
    let org_writes = if o.org_write_secs.is_zero() {
        Value::Null
    } else {
        let stop = Arc::new(AtomicBool::new(false));
        let sys_first = c.system_log();
        let cpu_first = cpu_secs();
        let started = Instant::now();
        let writers: Vec<_> = orgs
            .iter()
            .map(|org| {
                let (owner, id, stop) = (Arc::clone(&org.owner), org.id.clone(), Arc::clone(&stop));
                tokio::spawn(async move {
                    let mut kind = Kind::default();
                    let mut n = 0_u64;
                    while !stop.load(Ordering::Relaxed) {
                        n += 1;
                        let t = Instant::now();
                        let outcome = owner
                            .orgs()
                            .metadata(&id, json!({ "n": n }))
                            .await
                            .map(drop)
                            .map_err(|e| e.to_string());
                        if !stop.load(Ordering::Relaxed) {
                            kind.add(t.elapsed(), outcome);
                        }
                    }
                    kind
                })
            })
            .collect();
        tokio::time::sleep(o.org_write_secs).await;
        stop.store(true, Ordering::Relaxed);
        let secs = started.elapsed().as_secs_f64();
        let cpu = (cpu_secs() - cpu_first) / secs;
        let sys_rate = rate(sys_first, c.system_log(), secs);
        let mut all = Kind::default();
        for w in writers {
            all.merge(w.await.unwrap());
        }
        let mut summary = all.summary(secs);
        summary["systemEntriesPerSecond"] = json!(sys_rate);
        summary["cpuCores"] = json!(cpu);
        println!("organization writes: {summary}");
        summary
    };
    let family_end = c.family();
    let per_node = per_node(
        (&family_first, &family_load, secs),
        (
            &family_before_org_writes,
            &family_end,
            o.org_write_secs.as_secs_f64(),
        ),
    );
    println!("per node: {per_node}");
    let rss_end = rss_mib();
    // The root state's snapshot, as measured and projected: as one JSON document (what
    // the in-memory machine once wrote at every checkpoint, kept for comparison) and as
    // the rows the system group now keeps.
    let (measured_snapshot, projected_snapshot, measured_rows, projected_rows) = match c.root() {
        Some(root) => {
            let measured = snapshot_cost(&root);
            let measured_rows = rows_cost(&root);
            let copies = (o.project_users / root.accounts.records.len().max(1)).saturating_sub(1);
            let (projected, projected_rows) = if copies > 0 {
                let rss_before = rss_mib();
                let big = projected(&root, copies);
                let mut cost = snapshot_cost(&big);
                cost["stateRssMib"] = json!(rss_mib() - rss_before);
                let rows = rows_cost(&big);
                drop(big);
                (cost, rows)
            } else {
                (Value::Null, Value::Null)
            };
            (measured, projected, measured_rows, projected_rows)
        }
        None => (Value::Null, Value::Null, Value::Null, Value::Null),
    };
    println!("root as one document: measured {measured_snapshot}, projected {projected_snapshot}");
    println!("root as rows: measured {measured_rows}, projected {projected_rows}");
    let live_rows = match c
        .local
        .as_ref()
        .and_then(|l| l.nodes.iter().flatten().next())
    {
        Some(r) => root_rows_cost(&r.node).await,
        None => Value::Null,
    };
    println!("root's rows on node 1: {live_rows}");
    let family = c
        .local
        .as_ref()
        .and_then(|l| l.nodes.iter().flatten().next())
        .map_or(Value::Null, |r| {
            family_breakdown(&r.node.system_family_states())
        });
    let actions = writes.times.len() + reads.times.len() + refreshes.times.len();
    let errors = writes.errors + reads.errors + refreshes.errors;
    let report = json!({
        "orgs": o.orgs,
        "users": o.users,
        "signedUp": people.len(),
        "nodes": nodes,
        "urls": o.urls,
        "thinkMs": o.think.as_millis() as u64,
        "sysReadLeaseMs": o.sys_lease.as_millis() as u64,
        "signUp": {
            "seconds": sign_up_secs,
            "concurrency": o.sign_up_concurrency,
            "result": signup_summary,
            "systemEntriesPerSecond": sign_up_sys,
        },
        "load": {
            "seconds": secs,
            "actionsPerSecond": actions as f64 / secs,
            "offeredPerSecond": people.len() as f64 / o.think.as_secs_f64().max(1e-3),
            "errors": errors,
            "writes": writes.summary(secs),
            "reads": reads.summary(secs),
            "refreshes": refreshes.summary(secs),
            "systemEntriesPerSecond": sys_rate,
            "cpuCores": cpu_load,
        },
        "rssMib": c.local.as_ref().map(|_| json!({ "signedUp": rss_signed_up, "end": rss_end })),
        "rootSnapshot": { "measured": measured_snapshot, "projected": projected_snapshot },
        "rootRows": { "measured": measured_rows, "projected": projected_rows, "live": live_rows },
        "systemFamily": family,
        "orgWrites": org_writes,
        "clusterVersion": o.cluster_version,
        "refreshRotateAfterSecs": o.refresh_rotate_after.as_secs(),
        "perNode": per_node,
        "relay": relay_counts(),
    });
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
    if let Some(out) = o.out {
        std::fs::write(&out, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
        println!("wrote {out}");
    }
    // The cluster's nodes stop with the process.
    std::process::exit(0);
}
