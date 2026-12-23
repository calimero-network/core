//! Builds a Rust guest crate into a `calimero:app` component, and the tooling around an
//! app's ABI that `meroctl app` runs.
//!
//! - [`build_components`]: `cargo build --release --target wasm32-wasip2`, with the
//!   `calimero:abi` section lifted to the component's top level, plus the compute component
//!   when the app declares compute methods.
//! - [`build_components_cached`] and [`build_in_repo_cache`]: the same behind a
//!   content-addressed cache that many processes share.
//! - [`abi_of`], [`imports_of`] and [`with_abi`]: reading and rewriting a component's top level.
//! - [`codegen`], [`abi_tools`] and [`uses`]: typed clients and OpenAPI from an ABI, ABI
//!   diffs, and the apps an app calls.
//!
//! Spec: [Packaging & signing](https://calimero-network.github.io/core/build/packaging-signing/).
//! Crate guide: [`crates/app-build/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/app-build/AGENTS.md).

pub mod abi_tools;
mod at_build;
mod cache;
mod cargo;
pub mod codegen;
mod commons;
mod component;
#[cfg(feature = "at-build")]
mod snapshot;
pub mod uses;
mod wasm;

pub use cache::{
    build_bytes_in_repo_cache, build_component_cached, build_components_cached,
    build_in_repo_cache, build_in_repo_cache_with, cache_key, CachedApp,
};
pub use cargo::TARGET;
pub use component::{build_component, build_components, build_compute_component, Built, BuiltApp};
pub use wasm::{abi_of, imports_of, with_abi, ABI_SECTION};
