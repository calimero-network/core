//! Experiment: where a pipelined proposal's time under the proposal lock goes. Each step's
//! nanoseconds summed, logged every 5,000 proposals; on with `CALIMERO_LOCK_PROFILE=1`.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub const STEPS: [&str; 9] = [
    "wait_lock",
    "room",
    "lead_catch_up",
    "spec",
    "build",
    "predict",
    "apply_ahead",
    "hand_over",
    "flush",
];
static NS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
static N: AtomicU64 = AtomicU64::new(0);

pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("CALIMERO_LOCK_PROFILE").is_ok_and(|v| v == "1"))
}

pub fn add(step: usize, since: std::time::Instant) {
    if on() {
        let _ = NS[step].fetch_add(since.elapsed().as_nanos() as u64, Relaxed);
    }
}

/// One proposal finished its turn under the lock.
pub fn done() {
    if !on() {
        return;
    }
    let n = N.fetch_add(1, Relaxed) + 1;
    if n.is_multiple_of(5000) {
        let per: Vec<String> = STEPS
            .iter()
            .zip(&NS)
            .map(|(s, v)| format!("{s}={:.0}us", v.swap(0, Relaxed) as f64 / 5000.0 / 1000.0))
            .collect();
        tracing::info!("lock profile per proposal (last 5000): {}", per.join(" "));
    }
}
