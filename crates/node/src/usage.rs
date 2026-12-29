//! Per-app usage for billing, on `/metrics` (`calimero_app_*`).
//!
//! Each node counts only the WASM runs it made: an app's calls, `init`,
//! migrations and follow-ups on the leader that ran them, a strong view on the
//! leader, a stale view on the replica that answered it. A follower applies an
//! entry's diff and runs nothing, so it counts nothing for it, and a scraper
//! sums the nodes. A run whose result was thrown away (a leader race's entry
//! applied as a conflict, a deposed leader's entry, a component's timeout)
//! adds its CPU and memory but no call: the call is counted once, by the run
//! whose answer stood. An action counts once per attempt, on the leader that ran
//! it, once the attempt's end entry applied as that attempt's (another leader's
//! run of the same attempt adds its CPU and memory only).
//!
//! - CPU is the run's thread CPU time (`CLOCK_THREAD_CPUTIME_ID` around it, on
//!   the one thread it runs on; [`THREAD_CPU`]), elsewhere its wall time. An
//!   outbound request waits on a thread of its own, so its wait is not CPU.
//! - Memory is byte-seconds: the run's peak linear memory times its wall time
//!   (memory is held while a run waits). The peak is the most the engine granted
//!   the instance (`Usage::peak_memory`, from its resource limiter), the module's
//!   initial memory and every growth after it, as compute runs bill it. Peak ×
//!   wall is an upper bound of the byte-seconds held: a run that sits near its
//!   peak only briefly is overcharged, since integrating the curve would need the
//!   limiter to timestamp each growth. A run the engine never ran (a fault before
//!   it started) has no peak and is billed the linear memory its module declares
//!   ([`declared_memory`]).
//! - Call units ([`write_units`], [`read_units`]) weigh a run by its fuel and the bytes it
//!   writes. A logged run's are on its entry and in the app's usage book, a timed-out one's too
//!   ([The usage book](https://calimero-network.github.io/core/protocol/execution/#the-usage-book));
//!   the leader that ran it adds the same number here. A view's are only here.
//! - State and blob bytes are gauges, sampled every [`SAMPLE_EVERY`] from the
//!   replica's own state ([`crate::app::AppMachine::storage_stats`]); every
//!   replica reports the same app, so a scraper takes one, never the sum.
//!
//! Labels are opaque ids only: `app`, its customer `org` ([`app_org`]), the
//! `developer` billed for it ([`developer`]), and `kind`; and `unit`, a name an
//! app's action reported usage under (`env::usage`), at most
//! `MAX_USAGE_UNITS` (32) per app and 128 bytes of `[a-z0-9_:./-]` each. `org` and
//! `developer` are functions of `app` (one value each per app at a time), so
//! they add no series: a node exports at most 51 series per app it hosts (5
//! call kinds, 4 of call units, CPU, memory, 4 compute, outbound, state, disk, blobs, 32 units), and an app that changes
//! payer or developer starts over under the new values (`Usage::entry`).
//! An app's series go once it leaves this node (deleted, or its replica moved).
//! Counters start at zero when the process starts.
//!
//! A compute run's usage is what its job nodes signed they used, for every
//! attempt that left a signed report however the run ended, counted by the one
//! node that built the entry leaving that attempt behind (the leader of its
//! term), once that entry is applied there. An attempt left behind with no
//! signed report (a job node that went silent) has no known usage: it adds to
//! `calimero_app_compute_unaccounted_attempts_total` instead of to nothing.
//!
//! Egress ([`egress`]) adds at most 22 series per app the cluster knows: 20 of
//! `calimero_app_egress_bytes_total` (`via` api, events, blobs, frontend and
//! outbound, by 4 status classes) and 2 of `calimero_app_outbound_bytes_total`
//! (sent, received); at most 4 per deployment and per package (their frontend's).
//! They go once the cluster forgets the app, deployment or package
//! ([`Usage::retain_egress`]): a node answers an app's clients whether or not it
//! hosts a replica. With the 51 above, an app this node hosts costs at most 73
//! `calimero_app_*` series on it, and an app it only answers clients for at most 22.

pub mod egress;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use calimero_app_host::UnitMeter;

use crate::job_wire::ReportUsage;
use crate::types::AppRecord;

/// How often a node samples the state and blob bytes of the apps it hosts.
pub const SAMPLE_EVERY: Duration = Duration::from_secs(300);

// What a call unit holds: a run costs one, or as many as its largest figure fills, rounded up.
const WRITE_UNIT_FUEL: u64 = 10_000_000;
const WRITE_UNIT_BYTES: u64 = 4_096; // keys and values the entry writes
const READ_UNIT_FUEL: u64 = 1_000_000;

/// Bytes in a WebAssembly page, unless a memory declares its own page size.
const WASM_PAGE_BYTES: u64 = 65_536;

/// What a run was, for `calimero_app_calls_total{kind}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A logged run a request caused: a call, the app's `init`, a migration.
    Mutation,
    /// A view, strong or stale, and a declared view called through `/intents`.
    View,
    /// A run the node made for the app: an event handler, a timer, an xcall
    /// (counted on the app it called).
    FollowUp,
    /// A compute run on a job node whose last attempt left its signed report.
    Compute,
    /// One attempt at an `#[app::action]`, run by the app's leader outside the log, whose
    /// end (done, failed, or timed out and retried) applied.
    Action,
}

impl Kind {
    const ALL: [Self; 5] = [
        Self::Mutation,
        Self::View,
        Self::FollowUp,
        Self::Compute,
        Self::Action,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Mutation => "mutation",
            Self::View => "view",
            Self::FollowUp => "followup",
            Self::Compute => "compute",
            Self::Action => "action",
        }
    }
}

/// The call units of a logged run (or an action's attempt) that used `fuel` and wrote `bytes`.
#[must_use]
pub fn write_units(fuel: u64, bytes: u64) -> u64 {
    fuel.div_ceil(WRITE_UNIT_FUEL)
        .max(bytes.div_ceil(WRITE_UNIT_BYTES))
        .max(1)
}

/// The call units of a view that used `fuel`.
#[must_use]
pub fn read_units(fuel: u64) -> u64 {
    fuel.div_ceil(READ_UNIT_FUEL).max(1)
}

pub use calimero_control_plane::usage::app_org;

/// An account as a developer billed for its deployments' instances:
/// `account:{account}` (`:` is not base64url, so it never collides with an
/// organization's id).
#[must_use]
pub fn account_payer(account: &str) -> String {
    format!("account:{account}")
}

/// Who is billed for an app's usage on Calimero Cloud: the owner of the
/// deployment it was created from (`AppRecord::deployment`, a developer's
/// offer a customer instantiated), in [`app_org`]'s form (an org's id, or
/// `account:{id}`); for an app made from a release directly, its [`app_org`].
/// `deployment` is the [`Deployment`] the app names, if it still exists.
///
/// The daily fuel cap (`Quotas::max_fuel_per_developer_per_day`) always follows the developer;
/// the per-payer quotas do from `Feature::DeploymentQuotaPayer` (`SystemState::quota_payer`).
///
/// [`Deployment`]: crate::system::Deployment
#[must_use]
pub fn developer(app: &AppRecord, deployment: Option<&crate::system::Deployment>) -> String {
    deployment.map_or_else(
        || app_org(app),
        |d| calimero_control_plane::usage::deployer_payer(&d.owner),
    )
}

pub use calimero_app_engine_wasmtime::{measure, Measured as Run, THREAD_CPU};

/// The linear memory `wasm` declares at instantiation, in bytes: every memory
/// of a core module, or of each core module a component nests. 0 for bytes
/// that do not parse.
#[must_use]
pub fn declared_memory(wasm: &[u8]) -> u64 {
    let mut bytes = 0_u64;
    for payload in wasmparser::Parser::new(0).parse_all(wasm) {
        let reader = match payload {
            Ok(wasmparser::Payload::MemorySection(reader)) => reader,
            Ok(_) => continue,
            Err(_) => break,
        };
        for memory in reader.into_iter().flatten() {
            let page = memory
                .page_size_log2
                .map_or(WASM_PAGE_BYTES, |log2| 1_u64 << log2.min(16));
            bytes = bytes.saturating_add(memory.initial.saturating_mul(page));
        }
    }
    bytes
}

/// Who an app's usage is billed to: its [`app_org`] and its [`developer`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Billed {
    pub payer: String,
    pub developer: String,
}

impl Billed {
    /// Who `app` is billed to, as the system state `s` stands.
    #[must_use]
    pub fn of(s: &crate::system::SystemState, app: &AppRecord) -> Self {
        let deployment = app
            .deployment
            .as_ref()
            .and_then(|d| s.deployments.records.get(d));
        Self {
            payer: app_org(app),
            developer: developer(app, deployment),
        }
    }
}

/// Where a run is billed: the app, who pays for it and the bundle it runs.
#[derive(Clone, Debug, Default)]
pub struct Meter {
    pub app: String,
    pub billed: Billed,
    pub bundle: String,
}

/// One app's counters on this node.
#[derive(Default)]
struct AppUsage {
    billed: Billed,
    calls: [u64; Kind::ALL.len()],
    call_units: [u64; Kind::ALL.len()],
    cpu: Duration,
    /// Linear memory bytes × wall nanoseconds.
    memory: u128,
    /// Requests its runs handed the outbound transport.
    outbound: Arc<AtomicU64>,
    /// The last sample: (state bytes, blob bytes).
    stored: Option<(u64, u64)>,
    /// The last sample of the disk its rows take.
    disk: Option<u64>,
    /// What the compute runs this node ended for the app measured.
    compute: ReportUsage,
    /// Compute attempts this node left behind with no signed report.
    unaccounted: u64,
    /// What its actions on this node reported (`action.usage`), at most `MAX_USAGE_UNITS` units.
    units: UnitMeter,
}

/// Every app's usage on this node, in memory.
#[derive(Default)]
pub struct Usage {
    apps: Mutex<HashMap<String, AppUsage>>,
    /// The declared linear memory per bundle hash ([`declared_memory`]), for a run
    /// with no peak.
    memories: Mutex<HashMap<String, u64>>,
    /// Every app's egress on this node, by series key ([`egress`]).
    egress: Mutex<HashMap<String, egress::AppEgress>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Usage {
    /// `app`'s counters under `billed`. A payer or developer change (a
    /// transferred personal app) starts a new series from zero, so the new one
    /// is billed only for what follows.
    fn entry<'a>(
        apps: &'a mut HashMap<String, AppUsage>,
        app: &str,
        billed: &Billed,
    ) -> &'a mut AppUsage {
        let usage = apps.entry(app.to_owned()).or_default();
        if usage.billed != *billed {
            *usage = AppUsage {
                billed: billed.clone(),
                ..AppUsage::default()
            };
        }
        usage
    }

    /// Note the memory `bundle` declares, once per bundle.
    pub fn learn(&self, bundle: &str, wasm: &[u8]) {
        if lock(&self.memories).contains_key(bundle) {
            return;
        }
        let bytes = declared_memory(wasm);
        let _prev = lock(&self.memories).insert(bundle.to_owned(), bytes);
    }

    /// Add a run's CPU and memory: `peak` (the most linear memory the engine granted
    /// it) × its wall time, or the bundle's declared memory for a run the engine
    /// never ran (`None`).
    pub fn ran(&self, meter: &Meter, run: Run, peak: Option<u64>) {
        let memory = peak.unwrap_or_else(|| {
            lock(&self.memories)
                .get(&meter.bundle)
                .copied()
                .unwrap_or(0)
        });
        let mut apps = lock(&self.apps);
        let usage = Self::entry(&mut apps, &meter.app, &meter.billed);
        usage.cpu = usage.cpu.saturating_add(run.cpu);
        usage.memory = usage
            .memory
            .saturating_add(u128::from(memory).saturating_mul(run.wall.as_nanos()));
    }

    /// Count a call whose answer stood.
    pub fn called(&self, meter: &Meter, kind: Kind) {
        let mut apps = lock(&self.apps);
        let usage = Self::entry(&mut apps, &meter.app, &meter.billed);
        let n = &mut usage.calls[kind as usize];
        *n = n.saturating_add(1);
    }

    /// Add the call units of a run: a logged one's as its applied entry carries them, a view's
    /// as its answer stood.
    pub fn add_call_units(&self, meter: &Meter, kind: Kind, units: u64) {
        let mut apps = lock(&self.apps);
        let n = &mut Self::entry(&mut apps, &meter.app, &meter.billed).call_units[kind as usize];
        *n = n.saturating_add(units);
    }

    /// Add what compute attempts this node left behind signed they used; `reported`: a run's last
    /// attempt among them, which counts as a compute call.
    pub fn computed(&self, meter: &Meter, usage: &ReportUsage, reported: bool) {
        let mut apps = lock(&self.apps);
        let app = Self::entry(&mut apps, &meter.app, &meter.billed);
        app.compute.cpu_micros = app.compute.cpu_micros.saturating_add(usage.cpu_micros);
        app.compute.gib_micros = app.compute.gib_micros.saturating_add(usage.gib_micros);
        app.compute.fuel = app.compute.fuel.saturating_add(usage.fuel);
        if reported {
            let n = &mut app.calls[Kind::Compute as usize];
            *n = n.saturating_add(1);
        }
    }

    /// Count compute attempts this node left behind with no signed report: their usage is unknown.
    pub fn unaccounted(&self, meter: &Meter, attempts: u64) {
        let mut apps = lock(&self.apps);
        let app = Self::entry(&mut apps, &meter.app, &meter.billed);
        app.unaccounted = app.unaccounted.saturating_add(attempts);
    }

    /// The counter of `app`'s outbound requests, for its run's client.
    #[must_use]
    pub fn outbound(&self, app: &str, billed: &Billed) -> Arc<AtomicU64> {
        let mut apps = lock(&self.apps);
        Arc::clone(&Self::entry(&mut apps, app, billed).outbound)
    }

    /// The counters `app`'s actions report into, for its run's host.
    #[must_use]
    pub fn units(&self, app: &str, billed: &Billed) -> UnitMeter {
        let mut apps = lock(&self.apps);
        Self::entry(&mut apps, app, billed).units.clone()
    }

    /// Record a sample of `app`'s state and blob bytes.
    pub fn stored(&self, app: &str, billed: &Billed, state: u64, blobs: u64) {
        let mut apps = lock(&self.apps);
        Self::entry(&mut apps, app, billed).stored = Some((state, blobs));
    }

    /// Record a sample of the disk `app`'s rows take on this replica.
    pub fn on_disk(&self, app: &str, billed: &Billed, bytes: u64) {
        let mut apps = lock(&self.apps);
        Self::entry(&mut apps, app, billed).disk = Some(bytes);
    }

    /// Drop the series of every app `hosted` does not name.
    pub fn retain(&self, hosted: impl Fn(&str) -> bool) {
        lock(&self.apps).retain(|app, _| hosted(app));
    }

    /// Append the `calimero_app_*` families. A counter's series appears once
    /// it counted something, and the blob gauge once the app holds a blob, so
    /// an app costs as few series as it uses.
    pub fn render(&self, out: &mut String) {
        let apps = lock(&self.apps);
        let mut rows: Vec<(&String, &AppUsage)> = apps.iter().collect();
        rows.sort_unstable_by(|a, b| a.0.cmp(b.0));
        let labels = |app: &str, u: &AppUsage| {
            format!(
                "app=\"{}\",org=\"{}\",developer=\"{}\"",
                escape(app),
                escape(&u.billed.payer),
                escape(&u.billed.developer)
            )
        };
        let clock = if THREAD_CPU {
            "thread CPU time"
        } else {
            "wall time"
        };
        let mut family = |name: &str, kind: &str, help: &str, samples: Vec<(String, String)>| {
            let _r = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}");
            for (labels, value) in samples {
                let _r = writeln!(out, "{name}{{{labels}}} {value}");
            }
        };
        let by_kind = |of: fn(&AppUsage) -> &[u64; Kind::ALL.len()]| {
            rows.iter()
                .flat_map(|(app, u)| {
                    Kind::ALL.iter().filter_map(move |k| {
                        let n = of(u)[*k as usize];
                        (n > 0).then(|| {
                            (
                                format!("{},kind=\"{}\"", labels(app, u), k.label()),
                                n.to_string(),
                            )
                        })
                    })
                })
                .collect()
        };
        family(
            "calimero_app_calls_total",
            "counter",
            "WASM calls this node ran for an app whose answer stood, by kind (mutation, view, followup, compute, action).",
            by_kind(|u| &u.calls),
        );
        family(
            "calimero_app_call_units_total",
            "counter",
            "Call units of the runs this node made for an app, by kind (mutation, view, followup, action): one per run, more for a heavy one.",
            by_kind(|u| &u.call_units),
        );
        family(
            "calimero_app_wasm_cpu_seconds_total",
            "counter",
            &format!("Seconds of {clock} this node's WASM runs for an app took."),
            rows.iter()
                .filter(|(_, u)| !u.cpu.is_zero())
                .map(|(app, u)| (labels(app, u), u.cpu.as_secs_f64().to_string()))
                .collect(),
        );
        family(
            "calimero_app_wasm_memory_byte_seconds_total",
            "counter",
            "Peak linear memory bytes times wall seconds of this node's WASM runs for an app (an upper bound of the byte-seconds held).",
            rows.iter()
                .filter(|(_, u)| u.memory > 0)
                .map(|(app, u)| (labels(app, u), (u.memory as f64 / 1e9).to_string()))
                .collect(),
        );
        family(
            "calimero_app_compute_cpu_seconds_total",
            "counter",
            "Seconds of CPU the compute runs this node ended for an app took on job nodes.",
            rows.iter()
                .filter(|(_, u)| u.compute.cpu_micros > 0)
                .map(|(app, u)| {
                    (
                        labels(app, u),
                        (u.compute.cpu_micros as f64 / 1e6).to_string(),
                    )
                })
                .collect(),
        );
        family(
            "calimero_app_compute_gib_seconds_total",
            "counter",
            "GiB-seconds of memory (peak times wall time) the compute runs this node ended for an app held on job nodes.",
            rows.iter()
                .filter(|(_, u)| u.compute.gib_micros > 0)
                .map(|(app, u)| (labels(app, u), (u.compute.gib_micros as f64 / 1e6).to_string()))
                .collect(),
        );
        family(
            "calimero_app_compute_fuel_total",
            "counter",
            "Fuel the compute runs this node ended for an app used on job nodes.",
            rows.iter()
                .filter(|(_, u)| u.compute.fuel > 0)
                .map(|(app, u)| (labels(app, u), u.compute.fuel.to_string()))
                .collect(),
        );
        family(
            "calimero_app_compute_unaccounted_attempts_total",
            "counter",
            "Compute attempts this node ended for an app with no signed report from their job node (silent, lost or stopped unanswered): their usage is unknown and in no compute total.",
            rows.iter()
                .filter(|(_, u)| u.unaccounted > 0)
                .map(|(app, u)| (labels(app, u), u.unaccounted.to_string()))
                .collect(),
        );
        family(
            "calimero_app_outbound_requests_total",
            "counter",
            "Outbound HTTPS requests an app's runs on this node sent.",
            rows.iter()
                .filter_map(|(app, u)| {
                    let n = u.outbound.load(Ordering::Relaxed);
                    (n > 0).then(|| (labels(app, u), n.to_string()))
                })
                .collect(),
        );
        family(
            "calimero_app_units_total",
            "counter",
            "What an app's actions on this node reported they used (`env::usage`), by the unit the app named.",
            rows.iter()
                .flat_map(|(app, u)| {
                    u.units.totals().into_iter().map(move |(unit, n)| {
                        (format!("{},unit=\"{}\"", labels(app, u), escape(&unit)), n.to_string())
                    })
                })
                .collect(),
        );
        family(
            "calimero_app_state_bytes",
            "gauge",
            "Key and value bytes of an app's state on this replica, sampled.",
            rows.iter()
                .filter_map(|(app, u)| u.stored.map(|(s, _)| (labels(app, u), s.to_string())))
                .collect(),
        );
        family(
            "calimero_app_disk_bytes",
            "gauge",
            "Approximate disk an app's log, state and metadata rows take on this replica, from table files (compressed, with indexes), sampled.",
            rows.iter()
                .filter_map(|(app, u)| u.disk.map(|d| (labels(app, u), d.to_string())))
                .collect(),
        );
        family(
            "calimero_app_blob_bytes",
            "gauge",
            "Bytes of the blobs an app holds, on this replica, sampled.",
            rows.iter()
                .filter_map(|(app, u)| {
                    u.stored
                        .filter(|(_, b)| *b > 0)
                        .map(|(_, b)| (labels(app, u), b.to_string()))
                })
                .collect(),
        );
    }
}

/// A label value as Prometheus text writes it. Ids need none of this; it keeps
/// a malformed one from breaking the exposition.
fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn billed(payer: &str, developer: &str) -> Billed {
        Billed {
            payer: payer.to_owned(),
            developer: developer.to_owned(),
        }
    }

    /// An app made from a release directly: its developer is its payer.
    fn meter(app: &str, payer: &str) -> Meter {
        Meter {
            app: app.to_owned(),
            billed: billed(payer, payer),
            bundle: "b".to_owned(),
        }
    }

    fn rendered(u: &Usage) -> String {
        let mut out = String::new();
        u.render(&mut out);
        out
    }

    /// A core module with one memory of `pages` initial pages, by hand.
    fn module(pages: u8) -> Vec<u8> {
        let mut m = b"\0asm\x01\0\0\0".to_vec();
        // Memory section (5): 3 bytes, one memory, no maximum, `pages` initial.
        m.extend([5, 3, 1, 0, pages]);
        m
    }

    #[test]
    fn a_modules_declared_memory_is_its_initial_pages() {
        assert_eq!(declared_memory(&module(3)), 3 * 65_536);
        assert_eq!(declared_memory(&module(0)), 0);
        assert_eq!(declared_memory(b"not wasm"), 0);
    }

    #[test]
    fn thread_cpu_time_counts_work_not_sleep() {
        let ((), slept) = measure(|| std::thread::sleep(Duration::from_millis(50)));
        assert!(slept.wall >= Duration::from_millis(50));
        if THREAD_CPU {
            assert!(slept.cpu < Duration::from_millis(25), "{slept:?}");
        }
        // 300 ms of spinning, of which 15 ms must count: a loaded runner
        // can deschedule the thread for most of a short window (CI saw 8 ms
        // of CPU in a 30 ms spin).
        let (_sum, busy) = measure(|| {
            let started = Instant::now();
            let mut x = 0_u64;
            while started.elapsed() < Duration::from_millis(300) {
                x = std::hint::black_box(x.wrapping_add(1));
            }
            x
        });
        assert!(busy.cpu >= Duration::from_millis(15), "{busy:?}");
    }

    #[test]
    fn runs_and_calls_render_as_counters_labelled_by_app_and_payer() {
        let u = Usage::default();
        u.learn("b", &module(2));
        let m = meter("app1", "org1");
        u.ran(
            &m,
            Run {
                cpu: Duration::from_millis(250),
                wall: Duration::from_secs(2),
            },
            None,
        );
        u.called(&m, Kind::Mutation);
        u.called(&m, Kind::Mutation);
        u.called(&m, Kind::View);
        u.called(&m, Kind::Action);
        let text = rendered(&u);
        for line in [
            "calimero_app_calls_total{app=\"app1\",org=\"org1\",developer=\"org1\",kind=\"mutation\"} 2",
            "calimero_app_calls_total{app=\"app1\",org=\"org1\",developer=\"org1\",kind=\"view\"} 1",
            "calimero_app_calls_total{app=\"app1\",org=\"org1\",developer=\"org1\",kind=\"action\"} 1",
            "calimero_app_wasm_cpu_seconds_total{app=\"app1\",org=\"org1\",developer=\"org1\"} 0.25",
            // No peak (a run the engine never ran): the declared 2 pages × 2 s.
            "calimero_app_wasm_memory_byte_seconds_total{app=\"app1\",org=\"org1\",developer=\"org1\"} 262144",
            "# TYPE calimero_app_state_bytes gauge",
        ] {
            assert!(text.lines().any(|l| l == line), "no `{line}` in\n{text}");
        }
        assert!(!text.contains("kind=\"followup\""), "{text}");
        assert!(
            !text.contains("calimero_app_outbound_requests_total{"),
            "{text}"
        );
        assert!(
            !text.contains("calimero_app_state_bytes{"),
            "not sampled yet"
        );
    }

    #[test]
    fn a_write_unit_is_the_larger_of_fuel_and_bytes_rounded_up() {
        for (fuel, bytes, units) in [
            (0, 0, 1),
            (1, 1, 1),
            (10_000_000, 4_096, 1),
            (10_000_001, 0, 2),
            (0, 4_097, 2),
            (30_000_000, 5 * 4_096, 5),
            (60_000_000, 5 * 4_096, 6),
            (u64::MAX, 0, u64::MAX / 10_000_000 + 1),
            (0, u64::MAX, u64::MAX / 4_096 + 1),
        ] {
            assert_eq!(
                write_units(fuel, bytes),
                units,
                "{fuel} fuel, {bytes} bytes"
            );
        }
    }

    #[test]
    fn a_read_unit_is_its_fuel_rounded_up() {
        for (fuel, units) in [
            (0, 1),
            (1_000_000, 1),
            (1_000_001, 2),
            (u64::MAX, u64::MAX / 1_000_000 + 1),
        ] {
            assert_eq!(read_units(fuel), units, "{fuel} fuel");
        }
    }

    #[test]
    fn call_units_add_up_by_kind_and_stop_at_the_top() {
        let u = Usage::default();
        let m = meter("app1", "org1");
        u.add_call_units(&m, Kind::Mutation, 2);
        u.add_call_units(&m, Kind::Mutation, 3);
        u.add_call_units(&m, Kind::View, u64::MAX);
        u.add_call_units(&m, Kind::View, 1);
        let text = rendered(&u);
        for line in [
            "calimero_app_call_units_total{app=\"app1\",org=\"org1\",developer=\"org1\",kind=\"mutation\"} 5",
            "calimero_app_call_units_total{app=\"app1\",org=\"org1\",developer=\"org1\",kind=\"view\"} 18446744073709551615",
        ] {
            assert!(text.lines().any(|l| l == line), "no `{line}` in\n{text}");
        }
        assert!(!text.contains("calimero_app_calls_total{"), "{text}");
    }

    #[test]
    fn a_runs_memory_is_its_peak_not_its_modules_declared_memory() {
        let u = Usage::default();
        u.learn("b", &module(2));
        let (grown, flat) = (meter("grown", "o"), meter("flat", "o"));
        let run = Run {
            cpu: Duration::from_millis(10),
            wall: Duration::from_secs(1),
        };
        // Grew from the declared 2 pages to 40; one that never grew is billed its 2.
        u.ran(&grown, run, Some(40 * 65_536));
        u.ran(&flat, run, Some(2 * 65_536));
        let text = rendered(&u);
        for line in [
            "calimero_app_wasm_memory_byte_seconds_total{app=\"grown\",org=\"o\",developer=\"o\"} 2621440",
            "calimero_app_wasm_memory_byte_seconds_total{app=\"flat\",org=\"o\",developer=\"o\"} 131072",
        ] {
            assert!(text.lines().any(|l| l == line), "no `{line}` in\n{text}");
        }
    }

    #[test]
    fn compute_runs_render_their_usage_and_count_as_calls_only_with_a_report() {
        let u = Usage::default();
        let m = meter("app1", "org1");
        let usage = ReportUsage {
            cpu_micros: 1_500_000,
            gib_micros: 2_000_000,
            fuel: 7,
        };
        u.computed(&m, &usage, true);
        u.computed(&m, &ReportUsage::default(), false);
        assert!(
            !rendered(&u).contains("calimero_app_compute_unaccounted_attempts_total{"),
            "none yet"
        );
        u.unaccounted(&m, 2);
        let text = rendered(&u);
        for line in [
            "calimero_app_compute_unaccounted_attempts_total{app=\"app1\",org=\"org1\",developer=\"org1\"} 2",
            "calimero_app_calls_total{app=\"app1\",org=\"org1\",developer=\"org1\",kind=\"compute\"} 1",
            "calimero_app_compute_cpu_seconds_total{app=\"app1\",org=\"org1\",developer=\"org1\"} 1.5",
            "calimero_app_compute_gib_seconds_total{app=\"app1\",org=\"org1\",developer=\"org1\"} 2",
            "calimero_app_compute_fuel_total{app=\"app1\",org=\"org1\",developer=\"org1\"} 7",
        ] {
            assert!(text.lines().any(|l| l == line), "no `{line}` in\n{text}");
        }
    }

    #[test]
    fn outbound_and_storage_series_appear_once_they_count() {
        let u = Usage::default();
        let sent = u.outbound("app1", &billed("account:alice", "account:alice"));
        let _prev = sent.fetch_add(3, Ordering::Relaxed);
        u.stored("app1", &billed("account:alice", "account:alice"), 120, 0);
        u.stored("app2", &billed("org2", "org2"), 10, 4096);
        u.on_disk("app2", &billed("org2", "org2"), 8192);
        let text = rendered(&u);
        for line in [
            "calimero_app_outbound_requests_total{app=\"app1\",org=\"account:alice\",developer=\"account:alice\"} 3",
            "calimero_app_state_bytes{app=\"app1\",org=\"account:alice\",developer=\"account:alice\"} 120",
            "calimero_app_state_bytes{app=\"app2\",org=\"org2\",developer=\"org2\"} 10",
            "calimero_app_blob_bytes{app=\"app2\",org=\"org2\",developer=\"org2\"} 4096",
            "calimero_app_disk_bytes{app=\"app2\",org=\"org2\",developer=\"org2\"} 8192",
        ] {
            assert!(text.lines().any(|l| l == line), "no `{line}` in\n{text}");
        }
        assert!(
            !text.contains("calimero_app_blob_bytes{app=\"app1\""),
            "{text}"
        );
        assert!(
            !text.contains("calimero_app_disk_bytes{app=\"app1\""),
            "not sampled yet: {text}"
        );
    }

    #[test]
    fn an_app_that_left_the_node_loses_its_series() {
        let u = Usage::default();
        u.called(&meter("stays", "o"), Kind::View);
        u.called(&meter("gone", "o"), Kind::View);
        u.retain(|app| app == "stays");
        let text = rendered(&u);
        assert!(text.contains("app=\"stays\""), "{text}");
        assert!(!text.contains("app=\"gone\""), "{text}");
    }

    #[test]
    fn a_new_payer_starts_from_zero() {
        let u = Usage::default();
        u.called(&meter("app1", "account:alice"), Kind::Mutation);
        u.called(&meter("app1", "account:bob"), Kind::Mutation);
        let text = rendered(&u);
        assert!(!text.contains("account:alice"), "{text}");
        assert!(text.contains(
            "calimero_app_calls_total{app=\"app1\",org=\"account:bob\",developer=\"account:bob\",kind=\"mutation\"} 1"
        ));
    }

    fn app(org: Option<&str>, deployment: Option<&str>) -> AppRecord {
        serde_json::from_value(serde_json::json!({
            "appId": "a", "name": "n", "group": 2, "bundle": "b", "owner": "carol",
            "org": org.unwrap_or("p-carol"), "replicas": [1], "createdAt": 0, "deployment": deployment,
        }))
        .unwrap()
    }

    fn state_with_deployment(id: &str, owner: serde_json::Value) -> crate::system::SystemState {
        let mut s = crate::system::SystemState::default();
        let d = serde_json::from_value(serde_json::json!({
            "id": id, "name": "dev", "owner": owner, "apps": {},
            "createdBy": "dev", "createdAt": 0,
        }))
        .unwrap();
        let _prev = s.deployments.records.insert(id.to_owned(), d);
        s
    }

    #[test]
    fn an_instance_of_a_deployment_is_billed_to_the_deployments_owner() {
        let s = state_with_deployment("d1", serde_json::json!({ "org": "devorg" }));
        let customer = app(Some("custorg"), Some("d1"));
        assert_eq!(
            Billed::of(&s, &customer),
            billed("custorg", "devorg"),
            "the customer's org keeps the quotas; the developer pays"
        );
        let s = state_with_deployment("d2", serde_json::json!({ "account": "dave" }));
        assert_eq!(
            Billed::of(&s, &app(None, Some("d2"))),
            billed("p-carol", "account:dave")
        );
    }

    #[test]
    fn an_app_made_from_a_release_is_billed_to_its_payer() {
        let s = crate::system::SystemState::default();
        assert_eq!(Billed::of(&s, &app(Some("o"), None)), billed("o", "o"));
        assert_eq!(
            Billed::of(&s, &app(None, None)),
            billed("p-carol", "p-carol")
        );
        // A deployment the state no longer has: the payer, never an empty label.
        assert_eq!(
            Billed::of(&s, &app(Some("o"), Some("gone"))),
            billed("o", "o")
        );
    }

    #[test]
    fn two_developers_apps_on_one_node_are_billed_apart() {
        let u = Usage::default();
        u.learn("b", &module(1));
        let a = Meter {
            app: "appA".to_owned(),
            billed: billed("custorg", "devA"),
            bundle: "b".to_owned(),
        };
        let b = Meter {
            app: "appB".to_owned(),
            billed: billed("custorg", "devB"),
            bundle: "b".to_owned(),
        };
        u.called(&a, Kind::Mutation);
        u.called(&a, Kind::Mutation);
        u.called(&b, Kind::View);
        let text = rendered(&u);
        for line in [
            "calimero_app_calls_total{app=\"appA\",org=\"custorg\",developer=\"devA\",kind=\"mutation\"} 2",
            "calimero_app_calls_total{app=\"appB\",org=\"custorg\",developer=\"devB\",kind=\"view\"} 1",
        ] {
            assert!(text.lines().any(|l| l == line), "no `{line}` in\n{text}");
        }
        assert!(
            !text.contains("developer=\"devB\",kind=\"mutation\""),
            "{text}"
        );
        assert!(!text.contains("developer=\"devA\",kind=\"view\""), "{text}");
    }

    #[test]
    fn a_new_developer_starts_from_zero() {
        let u = Usage::default();
        let mut m = meter("app1", "o");
        u.called(&m, Kind::Mutation);
        m.billed.developer = "dev".to_owned();
        u.called(&m, Kind::Mutation);
        let text = rendered(&u);
        assert!(
            text.contains("calimero_app_calls_total{app=\"app1\",org=\"o\",developer=\"dev\",kind=\"mutation\"} 1"),
            "{text}"
        );
        assert!(!text.contains("developer=\"o\""), "{text}");
    }

    #[test]
    fn label_values_are_escaped() {
        assert_eq!(escape("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }

    #[test]
    fn reported_units_are_one_series_each_under_the_apps_labels() {
        let u = Usage::default();
        let m = meter("app1", "org1");
        let units = u.units(&m.app, &m.billed);
        units.add("tokens_in:m-1", 12).unwrap();
        u.units(&m.app, &m.billed).add("tokens_in:m-1", 3).unwrap();
        units.add("tokens_out:m-1", 2).unwrap();
        let out = rendered(&u);
        assert!(
            out.contains("# TYPE calimero_app_units_total counter"),
            "{out}"
        );
        for line in [
            "calimero_app_units_total{app=\"app1\",org=\"org1\",developer=\"org1\",unit=\"tokens_in:m-1\"} 15",
            "calimero_app_units_total{app=\"app1\",org=\"org1\",developer=\"org1\",unit=\"tokens_out:m-1\"} 2",
        ] {
            assert!(out.lines().any(|l| l == line), "{line}\n{out}");
        }
    }
}
