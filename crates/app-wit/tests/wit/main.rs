//! Tests of the `calimero:app` WIT and the allow-lists `calimero-app-wit` exports, in one
//! test binary: `cargo test -p calimero-app-wit --test wit <module>::` runs one module.
//!
//! Each world is parsed from `crates/app-wit/wit/` with `wit-parser` and compared with the
//! lists the engine enforces, so the WIT and `crates/app-wit/src/lib.rs` cannot drift apart.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

mod allow_lists;
mod app_world;
mod common;
mod compute_world;
mod rebuild;
mod version_table;
mod world_name;
