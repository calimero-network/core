//! How long the log's disk syncs and its appends to followers take, for the node's
//! `/ops/metrics` ([Observability](https://calimero-network.github.io/core/operate/observability/#where-a-writes-time-goes)).
//!
//! Process-wide and lock-free: [`Timing::observe`] is two relaxed atomic adds on the write
//! path, beside an fsync or a network round. The node renders a [`TimingSnapshot`] of each
//! as a Prometheus histogram. In a test that runs several nodes in one process, each node
//! renders the sum of all of them, as its request metrics do.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Upper bounds, in seconds, of a [`Timing`]'s buckets: 50 µs doubling to about 3.3 s. A
/// synced write on a local NVMe disk takes tens of microseconds, on a network disk
/// milliseconds; an append to a follower is a network round plus its sync.
pub const TIMING_BUCKETS: [f64; 17] = [
    0.000_05, 0.000_1, 0.000_2, 0.000_4, 0.000_8, 0.001_6, 0.003_2, 0.006_4, 0.012_8, 0.025_6,
    0.051_2, 0.102_4, 0.204_8, 0.409_6, 0.819_2, 1.638_4, 3.276_8,
];

/// A latency histogram over [`TIMING_BUCKETS`], kept per bucket (not cumulative) so an
/// observation adds to one bucket only.
pub struct Timing {
    /// Observations in each bucket, the last one past every bound (`+Inf`).
    buckets: [AtomicU64; TIMING_BUCKETS.len() + 1],
    /// Total time observed, in nanoseconds.
    sum_nanos: AtomicU64,
}

/// One [`Timing`] read at a moment, cumulative as Prometheus wants it.
#[derive(Clone, Debug, PartialEq)]
pub struct TimingSnapshot {
    /// Observations at or under each of [`TIMING_BUCKETS`].
    pub cumulative: [u64; TIMING_BUCKETS.len()],
    /// Every observation (`+Inf`).
    pub count: u64,
    /// Total time observed, in seconds.
    pub sum_secs: f64,
}

impl Timing {
    /// An empty histogram, for a `static`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            buckets: [const { AtomicU64::new(0) }; TIMING_BUCKETS.len() + 1],
            sum_nanos: AtomicU64::new(0),
        }
    }

    /// Note one observation of `took`.
    pub fn observe(&self, took: Duration) {
        let secs = took.as_secs_f64();
        let i = TIMING_BUCKETS
            .iter()
            .position(|le| secs <= *le)
            .unwrap_or(TIMING_BUCKETS.len());
        let _prev = self.buckets[i].fetch_add(1, Ordering::Relaxed);
        let nanos = u64::try_from(took.as_nanos()).unwrap_or(u64::MAX);
        let _prev = self.sum_nanos.fetch_add(nanos, Ordering::Relaxed);
    }

    /// The histogram as it stands, its buckets summed up to each bound.
    #[must_use]
    pub fn snapshot(&self) -> TimingSnapshot {
        let mut cumulative = [0; TIMING_BUCKETS.len()];
        let mut running = 0_u64;
        for (slot, bucket) in cumulative.iter_mut().zip(&self.buckets) {
            running = running.saturating_add(bucket.load(Ordering::Relaxed));
            *slot = running;
        }
        let past = self.buckets[TIMING_BUCKETS.len()].load(Ordering::Relaxed);
        #[allow(
            clippy::cast_precision_loss,
            reason = "a sum of nanoseconds, shown in seconds"
        )]
        let sum_secs = self.sum_nanos.load(Ordering::Relaxed) as f64 / 1e9;
        TimingSnapshot {
            cumulative,
            count: running.saturating_add(past),
            sum_secs,
        }
    }
}

impl Default for Timing {
    fn default() -> Self {
        Self::new()
    }
}

/// Each sync of the write-ahead log that makes appended entries durable
/// (`store::Db::sync`, what an append's callback waits for).
pub static WAL_SYNC: Timing = Timing::new();

/// Each write that is synced as it is made (`store::Db::synced_write`: votes, purges,
/// snapshots' rows and the applied state where it is synced).
pub static SYNCED_WRITE: Timing = Timing::new();

/// Each append of entries to a follower this node leads, from sending it to the follower's
/// answer: the network round and the follower's own sync. Heartbeats (no entries) are not
/// counted.
pub static APPEND: Timing = Timing::new();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_observation_counts_in_its_bucket_and_every_bucket_above() {
        let t = Timing::new();
        t.observe(Duration::from_micros(300));
        t.observe(Duration::from_secs(10));
        let s = t.snapshot();
        assert_eq!(s.cumulative[1], 0, "100 µs");
        assert_eq!(s.cumulative[3], 1, "400 µs");
        assert_eq!(
            s.cumulative[TIMING_BUCKETS.len() - 1],
            1,
            "past the last bound"
        );
        assert_eq!(s.count, 2);
        assert!((s.sum_secs - 10.0003).abs() < 1e-9, "{}", s.sum_secs);
    }
}
