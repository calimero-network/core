//! An app's `calimero:abi` read the way clients use it.
//!
//! Everything starts from an [`AppAbi`]: [`load`] finds the ABI JSON in whatever the developer
//! has, [`AppAbi::from_json`] reads it, and the other modules turn it into what a client needs.
//!
//! - [`abi`]: the ABI JSON parsed whole, free-form keys included (`params`, `returns`,
//!   `errors`, `events`), with [`ty`] parsing its type strings.
//! - [`openapi`]: the ABI as an OpenAPI 3.1 document, which the node serves at
//!   `GET /apps/{app}/openapi.json` and `meroctl app codegen` writes.
//! - [`codegen`]: typed TypeScript, Python, Swift and Kotlin clients on top of mero-js,
//!   calimero-client-py, swift-sdk and kotlin-sdk; and [`codegen::rust`], the Rust clients an app
//!   calls the apps it `uses` through.
//! - [`diff`]: what changed between two ABIs and whether callers notice, which
//!   `meroctl app abi diff` prints and `meroctl app sign|pack --previous` checks before signing.
//! - [`load`]: the ABI of a `.wasm` component, an `.mpk` bundle, a `manifest.json` or a JSON
//!   file.
//!
//! The names every output gives the ABI's types (`Page<Booking>` → `Page_Booking`) come from
//! one private module, `names`, so the document and every client agree.
//!
//! Spec: [App interface (ABI)](https://calimero-network.github.io/core/build/app-abi/),
//! [Typed clients](https://calimero-network.github.io/core/build/guides/typed-clients/).
//! Crate guide: [`crates/app-abi/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/app-abi/AGENTS.md).

pub mod abi;
pub mod codegen;
pub mod diff;
pub mod load;
mod names;
pub mod openapi;
pub mod ty;

#[cfg(test)]
mod test_support;

pub use abi::AppAbi;
