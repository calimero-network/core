//! TEMPORARY measurement aid (not for merge): per-stage timing of the write path, printed to
//! stderr every 5 s when `CALIMERO_STAGE_STATS` is set.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Default, Clone, Copy)]
struct Stat {
    n: u64,
    total_ns: u128,
    max_ns: u128,
    items: u64,
}

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CALIMERO_STAGE_STATS").is_some())
}

fn table() -> &'static Mutex<BTreeMap<&'static str, Stat>> {
    static T: OnceLock<Mutex<BTreeMap<&'static str, Stat>>> = OnceLock::new();
    T.get_or_init(|| {
        let _printer = std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_secs(5));
            let snap = std::mem::take(&mut *table().lock().unwrap_or_else(|p| p.into_inner()));
            if snap.is_empty() {
                continue;
            }
            let mut out = String::from("STAGES (per 5 s window)\n");
            for (k, s) in snap {
                out.push_str(&format!(
                    "STAGE {k:<28} n={:<7} per_s={:<8.1} mean_us={:<9.1} max_us={:<9} busy_s_per_s={:<6.3} items/op={:.2}\n",
                    s.n,
                    s.n as f64 / 5.0,
                    s.total_ns as f64 / s.n.max(1) as f64 / 1e3,
                    s.max_ns / 1000,
                    s.total_ns as f64 / 5e9,
                    s.items as f64 / s.n.max(1) as f64,
                ));
            }
            eprint!("{out}");
        });
        Mutex::new(BTreeMap::new())
    })
}

pub(crate) fn record(name: &'static str, since: Instant, items: u64) {
    if !on() {
        return;
    }
    let ns = since.elapsed().as_nanos();
    let mut t = table().lock().unwrap_or_else(|p| p.into_inner());
    let s = t.entry(name).or_default();
    s.n += 1;
    s.total_ns += ns;
    s.max_ns = s.max_ns.max(ns);
    s.items += items;
}
