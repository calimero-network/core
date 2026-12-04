//! The API layer's node-local limiters, under one owner.
//!
//! Spec: [Node limits](https://calimero-network.github.io/core/protocol/limits/#node-limits)
//!
//! [`ApiLimits`] holds the four in-memory limiters requests meet before they
//! cost the node work: sealed-file exports and public view reads
//! ([`ExportLimits`]), sign-ups ([`SignUpLimit`]), visitors' calls through
//! public links ([`VisitorLimits`]) and API keys a fresh read found missing
//! ([`UnknownApiKeys`]). Each keeps its own private state and lock; nothing is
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
}
