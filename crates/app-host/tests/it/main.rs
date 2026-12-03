//! The host core's integration tests: one binary, a module per area of `HostCore`, each
//! checking the policy, limits and outcome its part of the
//! [env API](https://calimero-network.github.io/core/build/host-functions/) promises.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

mod common;

mod abi;
mod actions;
mod blobs;
mod compute;
mod context;
mod crypto;
mod events;
mod files;
mod fuel;
mod live_views;
mod ranges;
mod runs;
mod search;
mod storage;
mod xcalls;
