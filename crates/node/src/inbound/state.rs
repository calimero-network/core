//! What the inbound layer keeps in memory on one node: its rate buckets, its in-flight
//! permits, the secret methods' answers for a short while, and each instance's delivery log.
//! Nothing here is logged or replicated, so a restart starts every one of them empty
//! ([Limits](https://calimero-network.github.io/core/protocol/inbound/#limits)).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Requests a minute one instance's routes take on one node, all together.
pub const INBOUND_RATE_PER_INSTANCE: f64 = 600.0;
/// Requests a minute one node takes across every app's routes.
pub const INBOUND_RATE_PER_NODE: f64 = 6_000.0;
/// Requests of one instance in flight on one node.
pub const INBOUND_CONCURRENCY_PER_INSTANCE: usize = 16;
/// Requests in flight on one node across every app.
pub const INBOUND_CONCURRENCY_PER_NODE: usize = 128;
/// How long a secret method's answer is used before it is asked again; in memory only.
pub const INBOUND_SECRET_CACHE: Duration = Duration::from_secs(30);
/// Deliveries one instance's log keeps on one node; older ones are dropped.
pub const INBOUND_DELIVERIES_KEPT: usize = 200;
/// Rate buckets, permit sets, cached secrets and logs kept at once; past it the idle ones go.
const MAX_TRACKED: usize = 10_000;

/// One request a route took or refused, as its managers read it: never its path, query,
/// headers, body or the client's address.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(utoipa::ToSchema))]
pub struct Delivery {
    /// The route's name.
    pub route: String,
    /// When it arrived, Unix milliseconds.
    pub at_ms: u64,
    /// The status it was answered with.
    pub status: u16,
    /// The refusal's code (`BAD_SIGNATURE`, `STALE_TIMESTAMP`, `NO_SECRET`, `TOO_LARGE`,
    /// `RATE`, ...), none when the handler answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// The request body's size.
    pub bytes: u64,
    /// How long it took, milliseconds.
    pub ms: u64,
}

/// The inbound layer's node-local state.
pub struct InboundState {
    buckets: Mutex<HashMap<String, (f64, Instant)>>,
    node_permits: Arc<Semaphore>,
    app_permits: Mutex<HashMap<String, Arc<Semaphore>>>,
    secrets: Mutex<HashMap<(String, String), (Instant, Arc<Vec<String>>)>>,
    deliveries: Mutex<HashMap<String, VecDeque<Delivery>>>,
}

impl Default for InboundState {
    fn default() -> Self {
        Self {
            buckets: Mutex::default(),
            node_permits: Arc::new(Semaphore::new(INBOUND_CONCURRENCY_PER_NODE)),
            app_permits: Mutex::default(),
            secrets: Mutex::default(),
            deliveries: Mutex::default(),
        }
    }
}

/// The permits a request holds while it runs: one of the node's, one of its instance's.
pub struct Permits {
    _node: OwnedSemaphorePermit,
    _app: OwnedSemaphorePermit,
}

impl InboundState {
    /// Takes one token from bucket `key` of `per_minute`; false when it is empty.
    pub fn take(&self, key: &str, per_minute: f64) -> bool {
        self.bucket(key, per_minute, true)
    }

    /// Whether bucket `key` has a token, taking none.
    pub fn has(&self, key: &str, per_minute: f64) -> bool {
        self.bucket(key, per_minute, false)
    }

    fn bucket(&self, key: &str, per_minute: f64, take: bool) -> bool {
        let now = Instant::now();
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        if buckets.len() >= MAX_TRACKED && !buckets.contains_key(key) {
            buckets.retain(|_, b| b.1.elapsed() < Duration::from_secs(60));
            if buckets.len() >= MAX_TRACKED {
                return false;
            }
        }
        // A burst of at most a tenth of a minute's worth, refilled at the rate.
        let cap = (per_minute / 10.0).max(1.0);
        let bucket = buckets.entry(key.to_owned()).or_insert((cap, now));
        let tokens =
            (bucket.0 + now.duration_since(bucket.1).as_secs_f64() * per_minute / 60.0).min(cap);
        if tokens < 1.0 {
            *bucket = (tokens, now);
            return false;
        }
        *bucket = (if take { tokens - 1.0 } else { tokens }, now);
        true
    }

    /// A permit of the node's and one of `app`'s, without waiting; none while either is spent.
    pub fn permits(&self, app: &str) -> Option<Permits> {
        let node = Arc::clone(&self.node_permits).try_acquire_owned().ok()?;
        let set = {
            let mut sets = self
                .app_permits
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if sets.len() >= MAX_TRACKED && !sets.contains_key(app) {
                sets.retain(|_, s| s.available_permits() < INBOUND_CONCURRENCY_PER_INSTANCE);
                if sets.len() >= MAX_TRACKED {
                    return None;
                }
            }
            Arc::clone(
                sets.entry(app.to_owned())
                    .or_insert_with(|| Arc::new(Semaphore::new(INBOUND_CONCURRENCY_PER_INSTANCE))),
            )
        };
        let app = set.try_acquire_owned().ok()?;
        Some(Permits {
            _node: node,
            _app: app,
        })
    }

    /// The secret method's answer for `app`'s `route`, while it is under
    /// [`INBOUND_SECRET_CACHE`] old.
    pub fn cached_secret(&self, app: &str, route: &str) -> Option<Arc<Vec<String>>> {
        let cache = self.secrets.lock().unwrap_or_else(PoisonError::into_inner);
        let (at, values) = cache.get(&(app.to_owned(), route.to_owned()))?;
        (at.elapsed() < INBOUND_SECRET_CACHE).then(|| Arc::clone(values))
    }

    /// Keeps the secret method's answer for `app`'s `route`.
    pub fn cache_secret(&self, app: &str, route: &str, values: Arc<Vec<String>>) {
        let mut cache = self.secrets.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.len() >= MAX_TRACKED {
            cache.retain(|_, (at, _)| at.elapsed() < INBOUND_SECRET_CACHE);
        }
        if cache.len() < MAX_TRACKED {
            let _old = cache.insert((app.to_owned(), route.to_owned()), (Instant::now(), values));
        }
    }

    /// Adds `d` to `app`'s delivery log, dropping its oldest past [`INBOUND_DELIVERIES_KEPT`].
    pub fn deliver(&self, app: &str, d: Delivery) {
        let mut logs = self
            .deliveries
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if logs.len() >= MAX_TRACKED && !logs.contains_key(app) {
            // The instance whose last delivery is oldest makes room.
            let oldest = logs
                .iter()
                .min_by_key(|(_, l)| l.back().map_or(0, |d| d.at_ms))
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                let _gone = logs.remove(&k);
            }
        }
        let log = logs.entry(app.to_owned()).or_default();
        if log.len() >= INBOUND_DELIVERIES_KEPT {
            let _gone = log.pop_front();
        }
        log.push_back(d);
    }

    /// `app`'s delivery log on this node, oldest first.
    pub fn deliveries(&self, app: &str) -> Vec<Delivery> {
        let logs = self
            .deliveries
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        logs.get(app)
            .map(|l| l.iter().cloned().collect())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bucket_refuses_past_its_burst_and_peeking_takes_nothing() {
        let s = InboundState::default();
        // 600 a minute: a burst of 60.
        for _ in 0..60 {
            assert!(s.has("k", 600.0));
            assert!(s.take("k", 600.0));
        }
        assert!(!s.take("k", 600.0));
        assert!(!s.has("k", 600.0));
        assert!(s.take("other", 600.0), "buckets are apart");
    }

    #[test]
    fn permits_are_capped_per_instance_and_per_node() {
        let s = InboundState::default();
        let held: Vec<_> = (0..INBOUND_CONCURRENCY_PER_INSTANCE)
            .map(|_| s.permits("a").expect("a permit"))
            .collect();
        assert!(s.permits("a").is_none(), "the instance's are spent");
        assert!(s.permits("b").is_some(), "another instance's are not");
        drop(held);
        assert!(s.permits("a").is_some());
        let many: Vec<_> = (0..INBOUND_CONCURRENCY_PER_NODE)
            .filter_map(|i| s.permits(&format!("app{i}")))
            .collect();
        assert_eq!(many.len(), INBOUND_CONCURRENCY_PER_NODE);
        assert!(s.permits("z").is_none(), "the node's are spent");
    }

    #[test]
    fn the_delivery_log_keeps_the_newest() {
        let s = InboundState::default();
        for i in 0..(INBOUND_DELIVERIES_KEPT as u64 + 5) {
            s.deliver(
                "a",
                Delivery {
                    route: "r".into(),
                    at_ms: i,
                    status: 200,
                    code: None,
                    bytes: 0,
                    ms: 0,
                },
            );
        }
        let log = s.deliveries("a");
        assert_eq!(log.len(), INBOUND_DELIVERIES_KEPT);
        assert_eq!(log[0].at_ms, 5);
        assert!(s.deliveries("b").is_empty());
    }

    #[test]
    fn a_cached_secret_is_kept_per_route() {
        let s = InboundState::default();
        s.cache_secret("a", "r", Arc::new(vec!["x".into()]));
        assert_eq!(
            s.cached_secret("a", "r").as_deref(),
            Some(&vec!["x".to_owned()])
        );
        assert!(s.cached_secret("a", "other").is_none());
    }
}
