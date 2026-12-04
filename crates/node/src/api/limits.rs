//! The API layer's node-local limiters, under one owner.
//!
//! Spec: [Node limits](https://calimero-network.github.io/core/protocol/limits/#node-limits)
//!
//! [`ApiLimits`] holds the in-memory limiters requests meet before they
//! cost the node work: sealed-file exports and public view reads
//! ([`ExportLimits`]), sign-ups ([`SignUpLimit`]), visitors' calls through
//! public links ([`VisitorLimits`]), API keys a fresh read found missing
//! ([`UnknownApiKeys`]) and rated public methods ([`PublicRates`]). Each keeps its own private state and lock; nothing is
//! logged or replicated, so a restart starts every one of them empty.

use super::app_export::AppExports;
use super::{ExportLimits, SignUpLimit, UnknownApiKeys, VisitorLimits};

/// The API layer's limiters, one per kind of request they bound.
pub(crate) struct ApiLimits {
    /// How many exports each account (and each app with a grant, and public
    /// view reads) has asked of this node lately.
    exports: ExportLimits,
    /// The apps with a whole-app export under way.
    app_exports: AppExports,
    /// The accounts this node created lately.
    sign_ups: SignUpLimit,
    /// Visitors' calls through each public link, per visitor key.
    visitors: VisitorLimits,
    /// API keys a fresh read found missing lately, refused with no read
    /// (`api::credential`).
    unknown_api_keys: UnknownApiKeys,
    /// Runs of each rated public method by callers without an account
    /// (`#[app::public(rate)]`).
    public_rates: PublicRates,
}

/// The most rated public methods (app and method) tracked at once; past it the ones idle a
/// full window are dropped, and a new one is refused while none is.
pub(crate) const MAX_TRACKED_PUBLIC_METHODS: usize = 10_000;

/// A token bucket per rated public method: an app's `#[app::public(rate = "<n>/<unit>")]`
/// holds every caller without an account (anonymous, or a visitor through a public link)
/// together, on this node, to `n` runs per unit, so a visitor's self-chosen key (which
/// [`VisitorLimits`] counts) does not lift it.
#[derive(Default)]
pub(crate) struct PublicRates(
    std::sync::Mutex<std::collections::HashMap<(String, String), (f64, std::time::Instant)>>,
);

impl PublicRates {
    /// Takes one run of `app`'s `method` from its bucket of `rate`; false when it is empty.
    pub(crate) fn take(&self, app: &str, method: &str, rate: calimero_app_host::Rate) -> bool {
        let cap = f64::from(rate.calls);
        let per = rate.per.as_secs_f64();
        let now = std::time::Instant::now();
        let mut buckets = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let id = (app.to_owned(), method.to_owned());
        if buckets.len() >= MAX_TRACKED_PUBLIC_METHODS && !buckets.contains_key(&id) {
            buckets.retain(|_, b| b.1.elapsed().as_secs() < 3600);
            if buckets.len() >= MAX_TRACKED_PUBLIC_METHODS {
                return false;
            }
        }
        let bucket = buckets.entry(id).or_insert((cap, now));
        let tokens = (bucket.0 + now.duration_since(bucket.1).as_secs_f64() * cap / per).min(cap);
        if tokens < 1.0 {
            *bucket = (tokens, now);
            return false;
        }
        *bucket = (tokens - 1.0, now);
        true
    }
}

impl ApiLimits {
    /// Empty limiters around `sign_ups`, the node's sign-up limit
    /// (merod's `--sign-ups-per-minute`).
    pub(crate) fn new(sign_ups: SignUpLimit) -> Self {
        Self {
            exports: ExportLimits::default(),
            app_exports: AppExports::default(),
            sign_ups,
            visitors: VisitorLimits::default(),
            unknown_api_keys: UnknownApiKeys::default(),
            public_rates: PublicRates::default(),
        }
    }

    /// Exports and public view reads, per bucket key.
    pub(crate) fn exports(&self) -> &ExportLimits {
        &self.exports
    }

    /// Whether `by` has a start of bytes egress on `app` left, taking none; else the seconds
    /// until one is free.
    pub(crate) fn egress_start_left(&self, app: &str, by: &str) -> Result<(), u32> {
        self.exports.wait_for(&format!("egress:{app}:{by}"))
    }

    /// Takes one start of bytes egress by `by` on `app` from its budget of `per_minute`;
    /// refused, the seconds until the next start is free.
    pub(crate) fn egress_start(&self, app: &str, by: &str, per_minute: u32) -> Result<(), u32> {
        self.exports
            .take_or_wait(&format!("egress:{app}:{by}"), f64::from(per_minute), 1.0)
    }

    /// Apps being exported whole.
    pub(crate) fn app_exports(&self) -> &AppExports {
        &self.app_exports
    }

    /// Accounts created on this node.
    pub(crate) fn sign_ups(&self) -> &SignUpLimit {
        &self.sign_ups
    }

    /// Visitors' calls through public links.
    pub(crate) fn visitors(&self) -> &VisitorLimits {
        &self.visitors
    }

    /// API keys a fresh read found missing.
    pub(crate) fn unknown_api_keys(&self) -> &UnknownApiKeys {
        &self.unknown_api_keys
    }

    /// Rated public methods' runs by callers without an account.
    pub(crate) fn public_rates(&self) -> &PublicRates {
        &self.public_rates
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A rated method's bucket holds every caller without an account together: its
    /// declared calls, then nothing until the rate refills; another method has its own.
    #[test]
    fn a_rated_public_method_takes_its_rate_and_no_more() {
        let rates = PublicRates::default();
        let rate = calimero_app_host::Rate {
            calls: 3,
            per: std::time::Duration::from_secs(3600),
        };
        for _ in 0..3 {
            assert!(rates.take("app", "m", rate));
        }
        assert!(!rates.take("app", "m", rate), "the fourth in the hour");
        assert!(rates.take("app", "other", rate));
        assert!(rates.take("another", "m", rate));
    }
}
