//! The per-account budget of exports ([`ExportLimits`]), which the whole-app and per-file
//! exports of [`super::app_export`] spend from.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use crate::error::ApiError;
use crate::node::Node;

const MAX_EXPORTS_PER_MINUTE: f64 = 30.0; // exports one account may ask of one node per minute
const MAX_TRACKED_ACCOUNTS: usize = 4096; // accounts whose bucket is kept at once

const TOO_MANY_EXPORTS: &str = "TOO_MANY_EXPORTS";

/// A token bucket per account and per public read scope (`public:<id>`, `public:*`), each
/// refilled evenly over a minute.
#[derive(Default)]
pub struct ExportLimits(Mutex<HashMap<String, (f64, Instant, f64)>>);

/// `bucket`'s tokens at `now`, refilled evenly over a minute up to its rate.
fn refilled((tokens, at, rate): &(f64, Instant, f64), now: Instant) -> f64 {
    (tokens + now.duration_since(*at).as_secs_f64() * rate / 60.0).min(*rate)
}

/// Seconds until a bucket of `rate` per minute holding `tokens` holds `cost`.
fn wait_secs(tokens: f64, cost: f64, rate: f64) -> u32 {
    let wait = ((cost - tokens) * 60.0 / rate).ceil().max(1.0);
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a whole number of seconds, at least 1 and at most a minute per token"
    )]
    return wait as u32;
}

impl ExportLimits {
    /// Taking none, whether `key`'s bucket holds a token now; else the seconds until it does.
    pub(super) fn wait_for(&self, key: &str) -> Result<(), u32> {
        let buckets = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match buckets.get(key) {
            Some(b) if refilled(b, Instant::now()) < 1.0 => {
                Err(wait_secs(refilled(b, Instant::now()), 1.0, b.2))
            }
            _ => Ok(()),
        }
    }

    /// Takes a token from `key`'s bucket of `per_minute`; false when it is empty or the node
    /// tracks too many buckets.
    pub(super) fn take(&self, key: &str, per_minute: f64) -> bool {
        self.take_many(key, per_minute, 1.0)
    }

    /// Whether `key`'s bucket of `per_minute` holds a token now, which it does not take.
    pub(super) fn has(&self, key: &str, per_minute: f64) -> bool {
        let buckets = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        buckets
            .get(key)
            .map_or(per_minute >= 1.0, |(tokens, at, rate)| {
                (tokens + at.elapsed().as_secs_f64() * rate / 60.0).min(*rate) >= 1.0
            })
    }

    /// Takes `cost` tokens, at most `per_minute`, from `key`'s bucket, or none.
    pub(super) fn take_many(&self, key: &str, per_minute: f64, cost: f64) -> bool {
        self.take_or_wait(key, per_minute, cost).is_ok()
    }

    /// As [`Self::take_many`]; refused, the seconds until the bucket holds `cost` again.
    pub(super) fn take_or_wait(&self, key: &str, per_minute: f64, cost: f64) -> Result<(), u32> {
        let now = Instant::now();
        let mut buckets = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let refill = |b: &(f64, Instant, f64)| refilled(b, now);
        if buckets.len() >= MAX_TRACKED_ACCOUNTS && !buckets.contains_key(key) {
            buckets.retain(|_, b| refill(b) < b.2);
            if buckets.len() >= MAX_TRACKED_ACCOUNTS {
                return Err(1);
            }
        }
        let bucket = buckets
            .entry(key.to_owned())
            .or_insert((per_minute, now, per_minute));
        let tokens = refill(bucket);
        if tokens < cost {
            bucket.0 = tokens;
            bucket.1 = now;
            return Err(wait_secs(tokens, cost, bucket.2));
        }
        bucket.0 = tokens - cost;
        bucket.1 = now;
        Ok(())
    }
}

fn too_many_exports() -> ApiError {
    ApiError::new(
        429,
        TOO_MANY_EXPORTS,
        "too many exports; try again in a minute",
    )
}

/// `429 TOO_MANY_EXPORTS` unless `account`'s budget holds an export, which it does not spend.
pub(super) fn require_export_budget(node: &Node, account: &str) -> Result<(), ApiError> {
    if node
        .api_limits
        .exports()
        .has(account, MAX_EXPORTS_PER_MINUTE)
    {
        return Ok(());
    }
    Err(too_many_exports())
}

/// Takes one export from `account`'s budget, else `429 TOO_MANY_EXPORTS`.
pub(super) fn spend_export(node: &Node, account: &str) -> Result<(), ApiError> {
    if node
        .api_limits
        .exports()
        .take(account, MAX_EXPORTS_PER_MINUTE)
    {
        return Ok(());
    }
    Err(too_many_exports())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_gets_its_exports_and_no_more_and_others_are_not_affected() {
        let limits = ExportLimits::default();
        let allowed = (0..100)
            .filter(|_| limits.take("a", MAX_EXPORTS_PER_MINUTE))
            .count();
        assert_eq!(allowed, MAX_EXPORTS_PER_MINUTE as usize);
        assert!(limits.take("b", MAX_EXPORTS_PER_MINUTE));
    }

    #[test]
    fn a_refused_take_says_the_seconds_until_a_token_is_back() {
        let limits = ExportLimits::default();
        assert_eq!(limits.take_or_wait("a", 2.0, 1.0), Ok(()));
        assert_eq!(limits.take_or_wait("a", 2.0, 1.0), Ok(()));
        assert_eq!(limits.take_or_wait("a", 2.0, 1.0), Err(30));
        assert_eq!(limits.take_or_wait("b", 120.0, 120.0), Ok(()));
        assert_eq!(limits.take_or_wait("b", 120.0, 1.0), Err(1));
    }

    #[test]
    fn looking_for_a_token_takes_none() {
        let limits = ExportLimits::default();
        assert_eq!(limits.wait_for("a"), Ok(()));
        assert!(limits.take("a", 1.0));
        assert_eq!(limits.wait_for("a"), Err(60));
        assert_eq!(limits.wait_for("b"), Ok(()));
        assert!(!limits.take("a", 1.0));
    }

    #[test]
    fn a_node_tracking_too_many_busy_accounts_refuses_a_new_one() {
        let limits = ExportLimits::default();
        for n in 0..MAX_TRACKED_ACCOUNTS {
            assert!(limits.take(&format!("account-{n}"), MAX_EXPORTS_PER_MINUTE));
        }
        assert!(!limits.take("one-more", MAX_EXPORTS_PER_MINUTE));
        assert!(limits.take("account-0", MAX_EXPORTS_PER_MINUTE));
    }
}
