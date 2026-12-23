//! The engine end to end: real guests (`tests/guests/*`, each a crate of its own, built
//! through the repository's component cache) prepared and run on a replica engine or a
//! compute engine.
//!
//! One test binary, a module per area: `cargo test -p calimero-app-engine-wasmtime --test
//! engine cache::` runs one.
//!
//! | module       | what it pins down                                                  |
//! |--------------|--------------------------------------------------------------------|
//! | `limits`     | fuel, wall clock, memory, stack, pool, resources and write caps    |
//! | `isolation`  | fresh state per call, views that cannot write, host panics         |
//! | `prepare`    | which components install: imports, ABI, memories                   |
//! | `files`      | `calimero:app/files` and run outputs                               |
//! | `wasi`       | clocks, randomness, stdout/stderr and the refusing stubs           |
//! | `http`       | `wasi:http`: views refused, bodies that never block                |
//! | `cache`      | the authenticated artifact cache and its sweep                     |
//! | `compute`    | the compute world on a job node's engine                           |
//! | `host_fuel`  | host calls paying fuel for the work they do                        |

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

#[path = "../common/mod.rs"]
mod common;
mod fixture;

mod at_build;
mod cache;
mod compute;
mod files;
mod host_fuel;
mod http;
mod isolation;
mod limits;
mod prepare;
mod wasi;
